//! Son AAC par l'encodeur fourni avec Windows (Media Foundation).

use super::{Ctx, Res};
use crate::engine::audio::{BLOCK, RATE};
use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

/// Encodeur AAC-LC stéréo.
pub struct Aac {
    enc: IMFTransform,
    ready: VecDeque<Vec<u8>>,
    size: u32,
    blocks: i64,
    /// AudioSpecificConfig, à mettre dans le MP4 et le flux RTMP.
    pub config: Vec<u8>,
    /// Retard propre à l'encodeur, en échantillons.
    pub delay: i64,
}

// L'objet est créé dans l'appartement multifil de COM et ne sert qu'à un fil à la fois.
unsafe impl Send for Aac {}

impl Aac {
    pub fn new(bits_per_second: u32) -> Res<Aac> {
        unsafe { Self::open(bits_per_second) }
    }

    unsafe fn open(bits_per_second: u32) -> Res<Aac> {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_LITE).ctx("Media Foundation")?;
        let enc: IMFTransform = CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER).ctx("encodeur son de Windows")?;
        let kind = |format: &windows::core::GUID, bytes: u32| -> windows::core::Result<IMFMediaType> {
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            t.SetGUID(&MF_MT_SUBTYPE, format)?;
            t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
            t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes)?;
            Ok(t)
        };
        let input = kind(&MFAudioFormat_PCM, RATE as u32 * 4).ctx("format du son")?;
        input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4).ctx("format du son")?;
        let output = kind(&MFAudioFormat_AAC, bits_per_second / 8).ctx("format du son")?;
        enc.SetOutputType(0, &output, 0).ctx("format AAC")?;
        enc.SetInputType(0, &input, 0).ctx("format PCM")?;
        let size = enc.GetOutputStreamInfo(0).ctx("encodeur son")?.cbSize.max(8192);
        enc.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0).ctx("encodeur son")?;
        // AAC-LC, 48 kHz, stéréo.
        Ok(Aac { enc, ready: VecDeque::new(), size, blocks: 0, config: vec![0x11, 0x90], delay: DELAY })
    }

    /// Prend 1024 échantillons stéréo ; rend au plus un bloc AAC.
    pub fn encode(&mut self, pcm: &[i16]) -> Option<Vec<u8>> {
        if let Err(e) = unsafe { self.step(pcm) } {
            crate::log!("encodeur son : {}", e.message());
        }
        self.ready.pop_front()
    }

    unsafe fn step(&mut self, pcm: &[i16]) -> windows::core::Result<()> {
        let bytes = size_of_val(pcm);
        let buffer = MFCreateMemoryBuffer(bytes as u32)?;
        let mut p = std::ptr::null_mut();
        buffer.Lock(&mut p, None, None)?;
        std::ptr::copy_nonoverlapping(pcm.as_ptr() as *const u8, p, bytes);
        buffer.Unlock()?;
        buffer.SetCurrentLength(bytes as u32)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&buffer)?;
        let block = BLOCK as i64 * 10_000_000;
        s.SetSampleTime(self.blocks * block / RATE)?;
        s.SetSampleDuration(block / RATE)?;
        self.blocks += 1;
        self.enc.ProcessInput(0, &s, 0)?;
        loop {
            let out = MFCreateSample()?;
            out.AddBuffer(&MFCreateMemoryBuffer(self.size)?)?;
            let mut d = MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(Some(out)), ..Default::default() };
            let mut status = 0;
            let r = self.enc.ProcessOutput(0, std::slice::from_mut(&mut d), &mut status);
            let sample = ManuallyDrop::take(&mut d.pSample);
            drop(ManuallyDrop::take(&mut d.pEvents));
            match (r, sample) {
                (Ok(()), Some(s)) => {
                    let b = s.ConvertToContiguousBuffer()?;
                    let (mut p, mut n) = (std::ptr::null_mut(), 0);
                    b.Lock(&mut p, None, Some(&mut n))?;
                    let data = std::slice::from_raw_parts(p, n as usize).to_vec();
                    b.Unlock()?;
                    if !data.is_empty() {
                        self.ready.push_back(data);
                    }
                }
                (Err(e), _) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                (r, _) => return r,
            }
        }
    }
}

/// Mesuré par le test `audio_video_sync` sous Windows.
const DELAY: i64 = 2048;
