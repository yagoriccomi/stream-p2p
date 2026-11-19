//! Video decode on the GPU: a decoder MFT with a D3D11 device manager (DXVA), with
//! MF_LOW_LATENCY and CODECAPI_AVLowLatencyMode so each access unit comes out at once [ADR §2.1].
//! H.264: the Microsoft decoder; H.265/AV1: the first synchronous decoder MFT that takes the
//! D3D11 manager (the Store HEVC/AV1 extensions), else the format is not announced [20].
use std::mem::ManuallyDrop;

use windows::core::{Error, Interface, Result};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER};

use crate::encode::Codec;

pub struct Decoder {
    mft: IMFTransform,
    _mgr: IMFDXGIDeviceManager,
    pub codec: Codec,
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
    pub fn new(device: &ID3D11Device, codec: Codec) -> Result<Decoder> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
            let mft: IMFTransform = if codec == Codec::H264 { CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)? } else { find(codec)? };
            let (mut token, mut mgr) = (0u32, None);
            MFCreateDXGIDeviceManager(&mut token, &mut mgr)?;
            let mgr = mgr.unwrap();
            mgr.ResetDevice(device, token)?;
            mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, mgr.as_raw() as usize)?;
            mft.GetAttributes()?.SetUINT32(&MF_LOW_LATENCY, 1)?;
            // VT_UI4: the MS decoder rejects VT_BOOL with E_INVALIDARG.
            // The Store HEVC/AV1 decoders have no ICodecAPI: MF_LOW_LATENCY alone is enough there.
            if let Err(e) = mft.cast::<ICodecAPI>().and_then(|c| c.SetValue(&CODECAPI_AVLowLatencyMode, &crate::encode::var_u32(1))).or_else(|e| if codec == Codec::H264 { Err(e) } else { Ok(()) }) {
                eprintln!("decodificador: CODECAPI_AVLowLatencyMode recusado: {e}");
            }
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &codec.subtype())?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, (1920u64 << 32) | 1080)?; // the stream's SPS wins (STREAM_CHANGE)
            t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            mft.SetInputType(0, &t, 0)?;
            let mut d = Decoder { mft, _mgr: mgr, codec, w: 1920, h: 1080 };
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

    /// The formats this PC decodes on the GPU (each one opened once to be sure).
    /// `SP2P_TEST_NO_DEC=h265,av1` pretends this PC lacks them (exercises the fallback in tests).
    pub fn probe(device: &ID3D11Device) -> Vec<Codec> {
        let off: Vec<Codec> = std::env::var("SP2P_TEST_NO_DEC").unwrap_or_default().split(',').filter_map(Codec::parse).collect();
        [Codec::H264, Codec::H265, Codec::Av1].into_iter().filter(|c| !off.contains(c)).filter(|&c| Decoder::new(device, c).is_ok()).collect()
    }

    /// One access unit (Annex B; AV1: a temporal unit of sized OBUs) in (`t` in 100 ns); the newest picture out, if any.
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

/// First synchronous decoder MFT for `codec` (the async hardware ones need the event loop).
unsafe fn find(codec: Codec) -> Result<IMFTransform> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: codec.subtype() };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut n = 0u32;
    MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, Some(&input), None, &mut list, &mut n)?;
    let acts: Vec<IMFActivate> = (0..n as usize).filter_map(|i| (*list.add(i)).take()).collect();
    if !list.is_null() {
        CoTaskMemFree(Some(list as *const _));
    }
    let act = acts.first().ok_or_else(|| Error::new(MF_E_NOT_FOUND, format!("nenhum decodificador {}", codec.label())))?;
    act.ActivateObject()
}
