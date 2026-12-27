//! Son sous Windows (WASAPI). Trois écoutes : le micro, l'application vocale seule, et tout le reste.
//! Windows sait isoler un programme et ses enfants depuis la version 2004 ; avant, la voix reste
//! mêlée au jeu. Rien n'est modifié dans les réglages de son.

use super::{Ctx, Res};
use crate::engine::api::{Device, Track};
use crate::engine::audio::{Listen, Sink};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{mpsc, Arc, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{implement, Interface, Ref, HRESULT, HSTRING};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL, STGM_READ};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::CreateEventW;

/// Applications vocales, reconnues au nom de leur programme.
const VOICE: [&str; 9] = [
    "discord.exe", "discordptb.exe", "discordcanary.exe", "vesktop.exe", "legcord.exe", "ts3client_win64.exe", "teamspeak.exe",
    "mumble.exe", "guilded.exe",
];

/// Horloge de Windows, la même que celle des images capturées.
pub fn now() -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    unsafe {
        let f = *FREQ.get_or_init(|| {
            let mut f = 0;
            let _ = QueryPerformanceFrequency(&mut f);
            f.max(1)
        });
        let mut t = 0;
        let _ = QueryPerformanceCounter(&mut t);
        (t as i128 * 1_000_000_000 / f as i128) as i64
    }
}

pub struct Sound {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Sound {
    /// `failed` est appelé si le son du PC ne peut pas être écouté.
    pub fn start(what: Listen, sink: Sink, failed: impl Fn(String) + Send + 'static) -> Sound {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let thread = std::thread::Builder::new().name("son".into()).spawn(move || run(what, sink, &s, failed)).ok();
        Sound { stop, thread }
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Les micros, puis les programmes qui ont ouvert la sortie son.
pub fn list() -> (Vec<Device>, Vec<String>) {
    super::com();
    unsafe { (mics().unwrap_or_default(), apps().unwrap_or_default()) }
}

unsafe fn mics() -> windows::core::Result<Vec<Device>> {
    let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let list = all.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
    let mut out = vec![];
    for i in 0..list.GetCount()? {
        let d = list.Item(i)?;
        let raw = d.GetId()?;
        let id = raw.to_string().unwrap_or_default();
        CoTaskMemFree(Some(raw.0 as _));
        let name = d.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&PKEY_Device_FriendlyName)).map(|v| v.to_string());
        out.push(Device { name: name.unwrap_or_else(|_| format!("Micro {}", i + 1)), id });
    }
    Ok(out)
}

unsafe fn apps() -> windows::core::Result<Vec<String>> {
    let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let manager: IAudioSessionManager2 = all.GetDefaultAudioEndpoint(eRender, eConsole)?.Activate(CLSCTX_ALL, None)?;
    let sessions = manager.GetSessionEnumerator()?;
    let mut pids = vec![];
    for i in 0..sessions.GetCount()? {
        pids.push(sessions.GetSession(i)?.cast::<IAudioSessionControl2>()?.GetProcessId()?);
    }
    let me = std::process::id();
    let mut out: Vec<String> = processes().into_iter().filter(|p| p.0 != 0 && p.0 != me && pids.contains(&p.0)).map(|p| p.2).collect();
    out.sort();
    out.dedup();
    Ok(out)
}

fn run(what: Listen, sink: Sink, stop: &AtomicBool, failed: impl Fn(String)) {
    super::com();
    super::urgent();
    let mut ears: [Option<Ear>; 3] = Default::default();
    // `None` : pas encore regardé. `Some(0)` : aucune application vocale.
    let mut voice: Option<u32> = None;
    let mut told = false;
    let mut next = Instant::now();
    while !stop.load(Relaxed) {
        if Instant::now() >= next {
            next = Instant::now() + Duration::from_secs(2);
            let found = voice_process(what.voice.as_deref());
            if voice != Some(found) {
                voice = Some(found);
                (ears[Track::Game as usize], ears[Track::Voice as usize]) = (None, None);
            }
            for t in Track::ALL {
                let ear = &mut ears[t as usize];
                if ear.is_some() || (t == Track::Voice && found == 0) {
                    continue;
                }
                match unsafe { Ear::open(t, found, what.mic.as_deref()) } {
                    Ok(e) => *ear = Some(e),
                    // Un PC sans micro est normal ; un PC muet mérite d'être signalé.
                    Err(e) if t == Track::Game && !told => {
                        told = true;
                        failed(format!("le son n'est pas disponible : {e}"));
                    }
                    Err(_) => {}
                }
            }
        }
        for t in Track::ALL {
            // Casque débranché ou changé : on rouvre l'écoute au prochain tour.
            if ears[t as usize].as_ref().is_some_and(|e| unsafe { e.drain(t, &sink) }.is_err()) {
                ears[t as usize] = None;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct Ear {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: Option<HANDLE>,
}

impl Drop for Ear {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
            if let Some(e) = self.event {
                let _ = CloseHandle(e);
            }
        }
    }
}

impl Ear {
    unsafe fn open(track: Track, voice: u32, mic: Option<&str>) -> Res<Ear> {
        match track {
            Track::Mic => Ear::device(eCapture, mic),
            Track::Voice => Ear::process(voice, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE),
            // Sans application vocale, on écarte au moins nos propres bips.
            Track::Game => {
                let but = if voice == 0 { std::process::id() } else { voice };
                Ear::process(but, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE).or_else(|_| Ear::device(eRender, None))
            }
        }
    }

    unsafe fn device(flow: EDataFlow, id: Option<&str>) -> Res<Ear> {
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ctx("périphériques son")?;
        let usual = || all.GetDefaultAudioEndpoint(flow, eConsole);
        let d = match id.and_then(|i| all.GetDevice(&HSTRING::from(i)).ok()) {
            // Débranché, il existe encore mais ne s'ouvre pas.
            Some(d) if d.GetState().is_ok_and(|s| s == DEVICE_STATE_ACTIVE) => Ok(d),
            _ => usual(),
        }
        .ctx("aucun périphérique son")?;
        let client: IAudioClient = d.Activate(CLSCTX_ALL, None).ctx("périphérique son")?;
        let loopback = if flow == eRender { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };
        Ear::start(client, loopback, None)
    }

    unsafe fn process(pid: u32, mode: PROCESS_LOOPBACK_MODE) -> Res<Ear> {
        let params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS { TargetProcessId: pid, ProcessLoopbackMode: mode },
            },
        };
        /// Un PROPVARIANT de type VT_BLOB, écrit à la main : Windows ne fait que le lire.
        #[repr(C)]
        struct Blob {
            vt: u16,
            reserved: [u16; 3],
            size: u32,
            data: *const AUDIOCLIENT_ACTIVATION_PARAMS,
        }
        const VT_BLOB: u16 = 65;
        const _: () = assert!(size_of::<Blob>() == size_of::<PROPVARIANT>());
        let blob = Blob { vt: VT_BLOB, reserved: [0; 3], size: size_of_val(&params) as u32, data: &params };
        let (tx, rx) = mpsc::channel();
        let done: IActivateAudioInterfaceCompletionHandler = Done(tx).into();
        let what = "écoute d'un programme";
        let path = VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK;
        let op = ActivateAudioInterfaceAsync(path, &IAudioClient::IID, Some(&blob as *const _ as *const PROPVARIANT), &done).ctx(what)?;
        rx.recv_timeout(Duration::from_secs(3)).map_err(|_| format!("{what} : pas de réponse"))?;
        let (mut code, mut client) = (HRESULT(0), None);
        op.GetActivateResult(&mut code, &mut client).ctx(what)?;
        code.ok().ctx(what)?;
        let client: IAudioClient = client.ok_or(what)?.cast().ctx(what)?;
        let event = CreateEventW(None, false, false, None).ctx(what)?;
        Ear::start(client, AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK, Some(event))
    }

    unsafe fn start(client: IAudioClient, flags: u32, event: Option<HANDLE>) -> Res<Ear> {
        const FLOAT: u16 = 3;
        let f = WAVEFORMATEX {
            wFormatTag: FLOAT,
            nChannels: 2,
            nSamplesPerSec: 48_000,
            nAvgBytesPerSec: 48_000 * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        // Windows convertit lui-même vers notre format, quel que soit le périphérique.
        let flags = flags | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        let ready = || -> windows::core::Result<IAudioCaptureClient> {
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &f, None)?;
            if let Some(e) = event {
                client.SetEventHandle(e)?;
            }
            let c = client.GetService()?;
            client.Start()?;
            Ok(c)
        };
        match ready() {
            Ok(capture) => Ok(Ear { client, capture, event }),
            Err(e) => {
                if let Some(h) = event {
                    let _ = CloseHandle(h);
                }
                Err(e).ctx("ouverture du son")
            }
        }
    }

    unsafe fn drain(&self, track: Track, sink: &Sink) -> windows::core::Result<()> {
        // Les paquets en attente se suivent : le dernier finit maintenant, ou à l'heure que donne Windows.
        let mut pcm: Vec<f32> = vec![];
        let mut end = now();
        while self.capture.GetNextPacketSize()? > 0 {
            let (mut p, mut n, mut flags, mut at) = (std::ptr::null_mut(), 0, 0, 0u64);
            self.capture.GetBuffer(&mut p, &mut n, &mut flags, None, Some(&mut at))?;
            let exact = at as i64 * 100 + n as i64 * 1_000_000_000 / 48_000;
            // Absente de certaines écoutes : on garde alors l'heure de lecture.
            let sure = flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0 && (exact - now()).abs() < 200_000_000;
            end = if sure { exact } else { now() };
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || p.is_null() {
                pcm.resize(pcm.len() + n as usize * 2, 0.0);
            } else {
                pcm.extend_from_slice(std::slice::from_raw_parts(p as *const f32, n as usize * 2));
            }
            self.capture.ReleaseBuffer(n)?;
        }
        if !pcm.is_empty() {
            sink(track, end - pcm.len() as i64 / 2 * 1_000_000_000 / 48_000, &pcm);
        }
        Ok(())
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Done(mpsc::Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Done_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

/// Numéro, numéro du parent et nom en minuscules de chaque programme ouvert.
fn processes() -> Vec<(u32, u32, String)> {
    let mut all = vec![];
    unsafe {
        let Ok(list) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return all };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(list, &mut e).is_ok();
        while more {
            let end = e.szExeFile.iter().position(|c| *c == 0).unwrap_or(0);
            all.push((e.th32ProcessID, e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..end]).to_lowercase()));
            more = Process32NextW(list, &mut e).is_ok();
        }
        let _ = CloseHandle(list);
    }
    all
}

/// Numéro du premier processus de l'application vocale, ou 0.
fn voice_process(chosen: Option<&str>) -> u32 {
    let mut found = processes();
    found.retain(|p| chosen.map_or_else(|| VOICE.contains(&p.2.as_str()), |c| c == p.2));
    // Discord lance plusieurs processus : on prend celui dont descendent les autres.
    found.iter().find(|p| !found.iter().any(|q| q.0 == p.1 && q.2 == p.2)).map_or(0, |p| p.0)
}
