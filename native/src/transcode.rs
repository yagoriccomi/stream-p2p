//! Slice 4: the one re-encoded rung for relay children whose link can't take the intact stream.
//! Decoded picture → D3D11 video processor (720p) → the GPU's H.264 MFT, all on the GPU; ported
//! from e2e/bench/native/src/bin/transcode.rs (4.2 ms per frame there [18]).
use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::time::Instant;

use windows::core::{Interface, Result};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Media::MediaFoundation::{METransformHaveOutput, METransformNeedInput};

use crate::capture::{tex, FPS};
use crate::decode::Frame;
use crate::encode::{Codec, Encoder, Profile};

pub const LOW_H: u32 = 720;
const LOW_FPS: u64 = 30;

pub struct Transcoder {
    d11: ID3D11Device,
    c11: ID3D11DeviceContext,
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    vp: ID3D11VideoProcessor,
    venum: ID3D11VideoProcessorEnumerator,
    query: ID3D11Query,
    enc: Encoder,
    need: u32,
    last_in: Option<u64>, // RTP time of the last picture fed
    inflight: VecDeque<(i64, u64, Instant)>, // sample time, extended RTP time, picture decoded at
    ready: Vec<LowAu>,
    pub input: (u32, u32),
    pub out: (u32, u32),
}

/// An encoded access unit for the low rung.
pub struct LowAu {
    pub data: Vec<u8>,
    pub rtp: u64,
    pub key: bool,
    pub ms: f64, // picture decoded to access unit out: what the rung adds to the hop
}

impl Transcoder {
    /// Hardware encoder only: the software MFT at 720p60 would starve the rest of the relay.
    pub fn new(d11: &ID3D11Device, c11: &ID3D11DeviceContext, w: u32, h: u32, bps: u32) -> Result<Transcoder> {
        let out = ((w * LOW_H / h) & !1, LOW_H);
        unsafe {
            let vdev: ID3D11VideoDevice = d11.cast()?;
            let vctx: ID3D11VideoContext = c11.cast()?;
            let cd = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL { Numerator: FPS, Denominator: 1 },
                InputWidth: w,
                InputHeight: h,
                OutputFrameRate: DXGI_RATIONAL { Numerator: FPS, Denominator: 1 },
                OutputWidth: out.0,
                OutputHeight: out.1,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };
            let venum = vdev.CreateVideoProcessorEnumerator(&cd)?;
            let vp = vdev.CreateVideoProcessor(&venum, 0)?;
            vctx.VideoProcessorSetStreamSourceRect(&vp, 0, true, Some(&RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 }));
            let mut query = None;
            d11.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }, Some(&mut query))?;
            // Constrained baseline decodes under any profile the child took (42e01f, 42001f, 4d001f).
            let enc = Encoder::new(d11, c11, out.0, out.1, FPS, Codec::H264, false, Profile::ConstrainedBaseline, bps)?;
            Ok(Transcoder { d11: d11.clone(), c11: c11.clone(), vdev, vctx, vp, venum, query: query.unwrap(), enc, need: 0, last_in: None, inflight: VecDeque::new(), ready: vec![], input: (w, h), out })
        }
    }

    pub fn bitrate(&self) -> u32 {
        self.enc.bitrate
    }
    pub fn set_bitrate(&mut self, bps: u32) -> Result<()> {
        self.enc.set_bitrate(bps)
    }
    pub fn force_key(&self) {
        self.enc.force_key()
    }

    /// One decoded picture in; false when the encoder had no room (the picture is skipped).
    pub fn push(&mut self, f: &Frame, rtp: u64, decoded: Instant) -> Result<bool> {
        self.events()?;
        // 30 fps: below 2 Mbps the GPU encoder sends ~2x its target at 60 fps, more than the
        // link that needed this rung takes. ponytail: fixed half rate; scale fps with the
        // estimate if a 60 fps low rung is needed.
        if self.need == 0 || self.last_in.is_some_and(|l| rtp < l + 90_000 / LOW_FPS - 300) {
            return Ok(false);
        }
        self.last_in = Some(rtp);
        unsafe {
            let ivd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: f.slice } },
            };
            let mut iv = None;
            self.vdev.CreateVideoProcessorInputView(&f.tex, &self.venum, &ivd, Some(&mut iv))?;
            // A fresh texture per picture: the async MFT may still read the previous one.
            let out = tex(&self.d11, self.out.0, self.out.1, DXGI_FORMAT_NV12, None)?;
            let ovd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            let mut ov = None;
            self.vdev.CreateVideoProcessorOutputView(&out, &self.venum, &ovd, Some(&mut ov))?;
            let streams = [D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: ManuallyDrop::new(iv), ..Default::default() }];
            let r = self.vctx.VideoProcessorBlt(&self.vp, ov.as_ref().unwrap(), 0, &streams);
            let [mut s] = streams;
            ManuallyDrop::drop(&mut s.pInputSurface);
            r?;
            // The scaled picture must be on the GPU before the MFT (another queue) reads it.
            self.c11.End(&self.query);
            let mut done = 0i32;
            while self.c11.GetData(&self.query, Some(&mut done as *mut _ as *mut _), 4, 0).is_err() || done == 0 {
                std::thread::yield_now();
            }
            let t = (rtp * 1000 / 9) as i64;
            self.enc.feed(&out, t)?;
            self.need -= 1;
            self.inflight.push_back((t, rtp, decoded));
            if self.inflight.len() > 2 * FPS as usize {
                self.inflight.pop_front();
            }
        }
        Ok(true)
    }

    /// Access units the encoder has ready.
    pub fn poll(&mut self) -> Result<Vec<LowAu>> {
        self.events()?;
        Ok(std::mem::take(&mut self.ready))
    }

    fn events(&mut self) -> Result<()> {
        while let Some(e) = self.enc.poll_event() {
            if e == METransformNeedInput.0 as u32 {
                self.need += 1;
            } else if e == METransformHaveOutput.0 as u32 {
                let Some((data, t)) = self.enc.take()? else { continue };
                while self.inflight.front().is_some_and(|f| f.0 < t) {
                    self.inflight.pop_front();
                }
                let Some((_, rtp, at)) = self.inflight.pop_front() else { continue };
                self.ready.push(LowAu { key: annexb_key(&data), data, rtp, ms: at.elapsed().as_secs_f64() * 1000.0 });
            }
        }
        Ok(())
    }
}

/// An Annex B access unit with an IDR slice.
pub fn annexb_key(au: &[u8]) -> bool {
    au.windows(4).any(|w| w[..3] == [0, 0, 1] && w[3] & 0x1f == 5)
}

/// The first RTP packet of an H.264 keyframe (RFC 6184): SPS or IDR alone, first in a STAP-A, or
/// the start of an FU-A. Where the relay may switch a child back to the intact stream.
pub fn starts_key(p: &[u8]) -> bool {
    match p.first().map(|b| b & 0x1f) {
        Some(5 | 7) => true,
        Some(24) => p.get(3).is_some_and(|b| matches!(b & 0x1f, 5 | 7)),
        Some(28) => p.get(1).is_some_and(|b| b & 0x80 != 0 && b & 0x1f == 5),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyframes() {
        assert!(annexb_key(&[0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 1, 0x65, 3]));
        assert!(!annexb_key(&[0, 0, 0, 1, 0x41, 9, 9]));
        assert!(starts_key(&[0x67, 0x42]));
        assert!(starts_key(&[0x78, 0, 10, 0x67, 0x42])); // STAP-A with SPS
        assert!(starts_key(&[0x7c, 0x85, 0])); // FU-A start of IDR
        assert!(!starts_key(&[0x7c, 0x05, 0])); // FU-A middle
        assert!(!starts_key(&[0x7c, 0x81, 0])); // FU-A start of a P slice
        assert!(!starts_key(&[0x41]));
    }
}
