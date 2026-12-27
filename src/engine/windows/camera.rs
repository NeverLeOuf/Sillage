//! Caméras, par Media Foundation. Chacune a son fil : une caméra en panne n'arrête jamais l'enregistrement.

use super::{Ctx, Res};
use crate::engine::api::{Device, Thumbnail};
use crate::engine::video::copy;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

pub struct Source {
    pub id: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

const FIRST: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

unsafe fn activates() -> windows::core::Result<Vec<IMFActivate>> {
    super::com();
    MFStartup(MF_VERSION, MFSTARTUP_LITE)?;
    let mut a = None;
    MFCreateAttributes(&mut a, 1)?;
    let Some(a) = a else { return Ok(vec![]) };
    a.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
    let (mut list, mut n) = (std::ptr::null_mut(), 0);
    MFEnumDeviceSources(&a, &mut list, &mut n)?;
    if list.is_null() {
        return Ok(vec![]);
    }
    let out = std::slice::from_raw_parts_mut(list, n as usize).iter_mut().filter_map(Option::take).collect();
    CoTaskMemFree(Some(list as _));
    Ok(out)
}

unsafe fn text(a: &IMFActivate, key: &windows::core::GUID) -> String {
    let (mut p, mut n) = (windows::core::PWSTR::null(), 0);
    if a.GetAllocatedString(key, &mut p, &mut n).is_err() {
        return String::new();
    }
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as _));
    s
}

unsafe fn id_of(a: &IMFActivate) -> String {
    text(a, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK)
}

/// Les caméras branchées.
pub fn list() -> Vec<Device> {
    unsafe {
        let all = activates().unwrap_or_default();
        all.iter().map(|a| Device { id: id_of(a), name: text(a, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME) }).collect()
    }
}

impl Source {
    /// `failed` est appelé si la caméra s'arrête.
    pub fn open(id: &str, frame: impl Fn(Thumbnail) + Send + Sync + 'static, failed: impl Fn(String) + Send + 'static) -> Res<Source> {
        let stop = Arc::new(AtomicBool::new(false));
        let (s, name) = (stop.clone(), id.to_string());
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new().name("caméra".into()).spawn(move || unsafe {
            let reader = match reader(&name) {
                Ok(r) => r,
                Err(e) => return drop(tx.send(Err(e))),
            };
            let _ = tx.send(Ok(()));
            while !s.load(Relaxed) {
                match next(&reader) {
                    Ok(Some(t)) => frame(t),
                    Ok(None) => {}
                    Err(e) => return failed(format!("la caméra s'est arrêtée : {e}")),
                }
            }
        });
        let thread = thread.map_err(|e| e.to_string())?;
        rx.recv().map_err(|_| "la caméra ne répond pas")??;
        Ok(Source { id: id.into(), stop, thread: Some(thread) })
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        // Le fil attend peut-être la prochaine image : il finira seul.
        self.stop.store(true, Relaxed);
        self.thread.take();
    }
}

unsafe fn reader(id: &str) -> Res<IMFSourceReader> {
    let a = activates().ctx("Caméras")?.into_iter().find(|a| id_of(a) == id).ok_or("la caméra choisie n'est pas branchée")?;
    let source: IMFMediaSource = a.ActivateObject().ctx("Ouverture de la caméra")?;
    let mut o = None;
    MFCreateAttributes(&mut o, 1).ctx("Caméra")?;
    let o = o.ok_or("caméra")?;
    // Windows décode et convertit lui-même (JPEG, YUY2...).
    o.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1).ctx("Caméra")?;
    let r = MFCreateSourceReaderFromMediaSource(&source, &o).ctx("Caméra")?;
    // La plus grande image jusqu'à 720p, à 24 images/s au moins si possible.
    let mut best: Option<((bool, u64), IMFMediaType)> = None;
    let mut i = 0;
    while let Ok(t) = r.GetNativeMediaType(FIRST, i) {
        i += 1;
        let size = t.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0);
        let rate = t.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0);
        let (w, h) = (size >> 32, size & 0xffff_ffff);
        let fps = (rate >> 32) as f64 / (rate & 0xffff_ffff).max(1) as f64;
        let score = (fps >= 24.0, w * h);
        if h <= 720 && best.as_ref().is_none_or(|b| score > b.0) {
            best = Some((score, t));
        }
    }
    if let Some((_, t)) = best {
        r.SetCurrentMediaType(FIRST, None, &t).ctx("Taille de la caméra")?;
    }
    let want = MFCreateMediaType().ctx("Caméra")?;
    want.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ctx("Caméra")?;
    want.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).ctx("Caméra")?;
    r.SetCurrentMediaType(FIRST, None, &want).ctx("Format de la caméra")?;
    Ok(r)
}

unsafe fn next(r: &IMFSourceReader) -> Res<Option<Thumbnail>> {
    let (mut flags, mut sample) = (0u32, None);
    r.ReadSample(FIRST, 0, None, Some(&mut flags), None, Some(&mut sample)).ctx("lecture")?;
    if flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32 != 0 {
        return Err("débranchée ou prise par un autre logiciel".into());
    }
    let Some(sample) = sample else { return Ok(None) };
    let t = r.GetCurrentMediaType(FIRST).ctx("format")?;
    let size = t.GetUINT64(&MF_MT_FRAME_SIZE).ctx("taille")?;
    let (w, h) = ((size >> 32) as usize, (size & 0xffff_ffff) as usize);
    // Négatif : lignes rangées de bas en haut.
    let stride = t.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(w as i32 * 4, |s| s as i32);
    let buffer = sample.ConvertToContiguousBuffer().ctx("image")?;
    let (mut p, mut n) = (std::ptr::null_mut(), 0);
    buffer.Lock(&mut p, None, Some(&mut n)).ctx("image")?;
    let data = std::slice::from_raw_parts(p, n as usize);
    let line = stride.unsigned_abs() as usize;
    let t = (data.len() >= line * h && line >= w * 4).then(|| {
        let mut rgba = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            let y = if stride < 0 { h - 1 - y } else { y };
            rgba.extend(data[y * line..y * line + w * 4].as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], 255]));
        }
        copy(&rgba, w, h, w * 4)
    });
    let _ = buffer.Unlock();
    Ok(t)
}
