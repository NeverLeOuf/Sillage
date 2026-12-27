//! Relecture d'une vidéo de Sillage : AMF décode, WASAPI joue le son.

use super::amf::{Decoded, Decoder};
use super::video::{read, readable, slice_of, device, Converter, Turn};
use super::{Ctx, Res};
use crate::bits::Codec;
use crate::engine::audio::RATE;
use crate::engine::play::{Fill, Keep, Next};
use crate::engine::video::copy;
use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Graphics::SizeInt32;
use windows::Win32::Graphics::Direct3D11::{ID3D11DeviceContext, ID3D11Texture2D};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL, CLSCTX_INPROC_SERVER};

/// Décodeur d'images, réduites à la taille voulue.
pub struct Frames {
    decoder: Decoder,
    conv: Converter,
    small: ID3D11Texture2D,
    ctx: ID3D11DeviceContext,
    keep: Arc<Keep>,
    /// Images que le décodeur, plein, n'a pas encore prises.
    waiting: VecDeque<(i64, Vec<u8>)>,
    ending: bool,
    drained: bool,
}

impl Frames {
    pub fn open(codec: Codec, size: (u32, u32), fps: u32, out: (u32, u32), keep: Arc<Keep>) -> Res<Frames> {
        super::com();
        unsafe {
            let (dev, ctx) = device()?;
            let decoder = Decoder::new(dev.as_raw(), codec, size.0, size.1).map_err(|e| {
                crate::log!("lecteur : {e}");
                format!("votre carte ne relit pas le {}", codec.name())
            })?;
            let source = SizeInt32 { Width: size.0 as i32, Height: size.1 as i32 };
            let conv = Converter::new(&dev, &ctx, source, out, fps, 1, Turn::ToRgb)?;
            let small = readable(&dev, &conv.outs[0].0)?;
            Ok(Frames { decoder, conv, small, ctx, keep, waiting: VecDeque::new(), ending: false, drained: false })
        }
    }

    pub fn push(&mut self, at: i64, data: Vec<u8>) -> Res<()> {
        self.waiting.push_back((at, data));
        self.submit()
    }

    fn submit(&mut self) -> Res<()> {
        while let Some((at, d)) = self.waiting.front() {
            if !self.decoder.submit(d, at / 100)? {
                return Ok(());
            }
            self.waiting.pop_front();
        }
        if self.ending && !self.drained {
            self.drained = self.decoder.drain();
        }
        Ok(())
    }

    /// Plus rien à décoder : les images retenues par le décodeur sortent.
    pub fn end(&mut self) {
        self.ending = true;
    }

    pub fn next(&mut self, wait: Duration) -> Res<Next> {
        let limit = Instant::now() + wait;
        loop {
            self.submit()?;
            match self.decoder.output()? {
                Decoded::End => return Ok(Next::End),
                Decoded::Image(image) => {
                    let at = image.pts() * 100;
                    // Écartée ici, une image ne coûte ni réduction ni copie.
                    if !self.keep.decoded(at) {
                        return Ok(Next::Nothing);
                    }
                    let raw = image.texture();
                    unsafe {
                        let texture = ID3D11Texture2D::from_raw_borrowed(&raw).ok_or("image décodée vide")?;
                        self.conv.run_slice(texture, slice_of(texture), 0)?;
                        self.ctx.CopyResource(&self.small, &self.conv.outs[0].0);
                        return Ok(Next::Image(at, read(&self.ctx, &self.small, copy)?));
                    }
                }
                Decoded::Nothing if Instant::now() >= limit => return Ok(Next::Nothing),
                Decoded::Nothing => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }
}

/// Décodeur AAC de Windows. Rend 1024 échantillons stéréo par bloc.
pub struct Aac {
    dec: IMFTransform,
    size: u32,
    blocks: i64,
}

// L'objet est créé dans l'appartement multifil de COM et ne sert qu'à un fil à la fois.
unsafe impl Send for Aac {}

impl Aac {
    pub fn new(config: &[u8]) -> Res<Aac> {
        let what = "décodeur son de Windows";
        unsafe {
            super::com();
            MFStartup(MF_VERSION, MFSTARTUP_LITE).ctx("Media Foundation")?;
            let dec: IMFTransform = CoCreateInstance(&CMSAACDecMFT, None, CLSCTX_INPROC_SERVER).ctx(what)?;
            let input = MFCreateMediaType().ctx(what)?;
            // HEAACWAVEINFO sans son WAVEFORMATEX : AAC brut, profil inconnu, puis la configuration.
            let mut info = vec![0u8; 12];
            info.extend_from_slice(config);
            let r = || -> windows::core::Result<()> {
                input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                input.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
                input.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE as u32)?;
                input.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
                input.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
                input.SetBlob(&MF_MT_USER_DATA, &info)?;
                dec.SetInputType(0, &input, 0)?;
                // Le décodeur propose ses formats de sortie : on prend le PCM 16 bits.
                for i in 0.. {
                    let t = dec.GetOutputAvailableType(0, i)?;
                    if t.GetGUID(&MF_MT_SUBTYPE)? == MFAudioFormat_PCM {
                        dec.SetOutputType(0, &t, 0)?;
                        break;
                    }
                }
                dec.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
            };
            r().ctx(what)?;
            let size = dec.GetOutputStreamInfo(0).ctx(what)?.cbSize.max(8192);
            Ok(Aac { dec, size, blocks: 0 })
        }
    }

    pub fn decode(&mut self, block: &[u8]) -> Vec<i16> {
        let mut pcm = unsafe { self.step(block) }.unwrap_or_default();
        pcm.resize(2048, 0);
        pcm
    }

    /// Retard propre au décodeur, en échantillons. Vérifié par `lecteur_joue_le_son_au_bon_moment`.
    pub fn delay(&self) -> i64 {
        // Il garde toujours un bloc d'avance.
        1024
    }

    /// À appeler avant de reprendre ailleurs.
    pub fn reset(&mut self) {
        let _ = unsafe { self.dec.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) };
    }

    unsafe fn step(&mut self, block: &[u8]) -> windows::core::Result<Vec<i16>> {
        let buffer = MFCreateMemoryBuffer(block.len() as u32)?;
        let mut p = std::ptr::null_mut();
        buffer.Lock(&mut p, None, None)?;
        std::ptr::copy_nonoverlapping(block.as_ptr(), p, block.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(block.len() as u32)?;
        let s = MFCreateSample()?;
        s.AddBuffer(&buffer)?;
        s.SetSampleTime(self.blocks * 1024 * 10_000_000 / RATE)?;
        self.blocks += 1;
        self.dec.ProcessInput(0, &s, 0)?;
        let mut pcm = vec![];
        loop {
            let out = MFCreateSample()?;
            out.AddBuffer(&MFCreateMemoryBuffer(self.size)?)?;
            let mut d = MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(Some(out)), ..Default::default() };
            let mut status = 0;
            let r = self.dec.ProcessOutput(0, std::slice::from_mut(&mut d), &mut status);
            let sample = ManuallyDrop::take(&mut d.pSample);
            drop(ManuallyDrop::take(&mut d.pEvents));
            match (r, sample) {
                (Ok(()), Some(s)) => {
                    let b = s.ConvertToContiguousBuffer()?;
                    let (mut p, mut n) = (std::ptr::null_mut(), 0);
                    b.Lock(&mut p, None, Some(&mut n))?;
                    let data = std::slice::from_raw_parts(p, n as usize);
                    pcm.extend(data.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes([b[0], b[1]])));
                    b.Unlock()?;
                }
                (Err(e), _) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(pcm),
                (Err(e), _) => return Err(e),
                (Ok(()), None) => return Ok(pcm),
            }
        }
    }
}

/// Sortie son. S'arrête quand on la lâche. Le moteur écarte déjà tout ce que joue Sillage.
pub struct Speaker {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Speaker {
    pub fn open(fill: Fill) -> Speaker {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let run = move || {
            super::com();
            if let Err(e) = unsafe { speak(fill, &s) } {
                crate::log!("lecture sans son : {e}");
            }
        };
        Speaker { stop, thread: std::thread::Builder::new().name("lecture-son".into()).spawn(run).ok() }
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

unsafe fn speak(mut fill: Fill, stop: &AtomicBool) -> Res<()> {
    let what = "sortie son";
    let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ctx(what)?;
    let device = all.GetDefaultAudioEndpoint(eRender, eConsole).ctx(what)?;
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None).ctx(what)?;
    const PCM: u16 = 1;
    let format = WAVEFORMATEX {
        wFormatTag: PCM,
        nChannels: 2,
        nSamplesPerSec: RATE as u32,
        nAvgBytesPerSec: RATE as u32 * 4,
        nBlockAlign: 4,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    let flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    // 60 ms d'avance, en unités de 100 ns.
    client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 600_000, 0, &format, None).ctx(what)?;
    let size = client.GetBufferSize().ctx(what)?;
    let render: IAudioRenderClient = client.GetService().ctx(what)?;
    client.Start().ctx(what)?;
    while !stop.load(Relaxed) {
        let room = size - client.GetCurrentPadding().ctx(what)?;
        if room > 0 {
            let p = render.GetBuffer(room).ctx(what)?;
            fill(std::slice::from_raw_parts_mut(p as *mut i16, room as usize * 2));
            render.ReleaseBuffer(room, 0).ctx(what)?;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = client.Stop();
    Ok(())
}
