//! H.264 decode on the GPU: the Microsoft decoder MFT with a D3D11 device manager (DXVA), with
//! MF_LOW_LATENCY and CODECAPI_AVLowLatencyMode so each access unit comes out at once [ADR §2.1].
use std::mem::ManuallyDrop;

use windows::core::{Error, Interface, Result};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

pub struct Decoder {
    mft: IMFTransform,
    _mgr: IMFDXGIDeviceManager,
    /// Picture size (display aperture: 1080, not the 1088 of the texture).
    pub w: u32,
    pub h: u32,
}

/// A decoded picture: slice `slice` of the decoder's texture array, valid while `_sample` lives.
pub struct Frame {
    _sample: IMFSample,
    pub tex: ID3D11Texture2D,
    pub slice: u32,
}

impl Decoder {
    pub fn new(device: &ID3D11Device) -> Result<Decoder> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
            let mft: IMFTransform = CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
            let (mut token, mut mgr) = (0u32, None);
            MFCreateDXGIDeviceManager(&mut token, &mut mgr)?;
            let mgr = mgr.unwrap();
            mgr.ResetDevice(device, token)?;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize)?;
            mft.GetAttributes()?.SetUINT32(&MF_LOW_LATENCY, 1)?;
            // VT_UI4: the MS decoder rejects VT_BOOL with E_INVALIDARG.
            if let Err(e) = mft.cast::<ICodecAPI>()?.SetValue(&CODECAPI_AVLowLatencyMode, &crate::encode::var_u32(1)) {
                eprintln!("decodificador: CODECAPI_AVLowLatencyMode recusado: {e}");
            }
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, (1920u64 << 32) | 1080)?; // the stream's SPS wins (STREAM_CHANGE)
            t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            mft.SetInputType(0, &t, 0)?;
            let mut d = Decoder { mft, _mgr: mgr, w: 1920, h: 1080 };
            d.set_nv12()?;
            if d.mft.GetOutputStreamInfo(0)?.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
                return Err(Error::new(E_FAIL, "o decodificador não entrega texturas D3D11 (sem DXVA)"));
            }
            d.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            d.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(d)
        }
    }

    fn set_nv12(&mut self) -> Result<()> {
        unsafe {
            for i in 0.. {
                let t = self.mft.GetOutputAvailableType(0, i)?;
                if t.GetGUID(&MF_MT_SUBTYPE)? != MFVideoFormat_NV12 {
                    continue;
                }
                self.mft.SetOutputType(0, &t, 0)?;
                let fs = t.GetUINT64(&MF_MT_FRAME_SIZE)?;
                (self.w, self.h) = ((fs >> 32) as u32, fs as u32);
                let mut a = MFVideoArea::default();
                let bytes = std::slice::from_raw_parts_mut(&mut a as *mut MFVideoArea as *mut u8, std::mem::size_of::<MFVideoArea>());
                if t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None).is_ok() && a.Area.cx > 0 && a.Area.cy > 0 {
                    (self.w, self.h) = (a.Area.cx as u32, a.Area.cy as u32);
                }
                return Ok(());
            }
            unreachable!()
        }
    }

    /// One Annex B access unit in (`t` in 100 ns); the newest picture out, if any.
    pub fn decode(&mut self, au: &[u8], t: i64) -> Result<Option<Frame>> {
        unsafe {
            let buf = MFCreateMemoryBuffer(au.len() as u32)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            std::ptr::copy_nonoverlapping(au.as_ptr(), p, au.len());
            buf.Unlock()?;
            buf.SetCurrentLength(au.len() as u32)?;
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            s.SetSampleTime(t)?;
            self.mft.ProcessInput(0, &s, 0)?;
            let mut last = None;
            loop {
                let mut db = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(None), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
                let mut st = 0u32;
                let r = self.mft.ProcessOutput(0, &mut db, &mut st);
                let s = ManuallyDrop::take(&mut db[0].pSample);
                ManuallyDrop::drop(&mut db[0].pEvents);
                match r {
                    Ok(()) => last = s,
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.set_nv12()?,
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                    Err(e) => return Err(e),
                }
            }
            let Some(sample) = last else { return Ok(None) };
            let dx: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
            let mut tex: Option<ID3D11Texture2D> = None;
            dx.GetResource(&ID3D11Texture2D::IID, &mut tex as *mut _ as *mut _)?;
            let slice = dx.GetSubresourceIndex()?;
            Ok(Some(Frame { _sample: sample, tex: tex.unwrap(), slice }))
        }
    }
}
