//! Audio I/O through the classic waveIn/waveOut API: available on every
//! Windows version and driver, event-driven (threads sleep in the kernel
//! between buffers), and waveOutReset stops playback instantly for barge-in.

use crate::orchestrator::Ev;
use crate::mic_select::{self, Input};
use crate::mic_watch::{MicState, MicWatch};
use crate::platform::{Mic, Speaker};
use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::{MMTIME, TIME_SAMPLES};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

fn format(rate: u32) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 1,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    }
}

struct EventHandle(HANDLE);
unsafe impl Send for EventHandle {}
impl Drop for EventHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

// ------------------------------------------------------------------ mic --

/// 16 kHz mono microphone. Frames of 20 ms go straight to the orchestrator.
pub struct WinMic {
    tx: Sender<Ev>,
    /// The current session's flag. Each start gets its own, so a thread that
    /// is still stuck opening a device cannot be revived by the next start.
    running: Mutex<Arc<AtomicBool>>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// The device to open, by name ("" = automatic).
    wanted: Mutex<String>,
}

impl WinMic {
    pub fn new(tx: Sender<Ev>) -> Self {
        WinMic { tx, running: Mutex::new(Arc::new(AtomicBool::new(false))), thread: Mutex::new(None), wanted: Mutex::default() }
    }
}

impl Mic for WinMic {
    fn choose(&self, name: &str) {
        *self.wanted.lock().unwrap() = name.to_string();
    }
    fn start(&self) -> Result<(), String> {
        if self.is_open() {
            return Ok(());
        }
        let running = Arc::new(AtomicBool::new(true));
        *self.running.lock().unwrap() = running.clone();
        let (rtx, rrx) = unbounded::<Result<(), String>>();
        let flag = running.clone();
        let tx = self.tx.clone();
        let wanted = self.wanted.lock().unwrap().clone();
        let h = std::thread::Builder::new()
            .name("glide-mic".into())
            .spawn(move || unsafe { mic_thread(tx, flag, rtx, wanted) })
            .map_err(|e| e.to_string())?;
        *self.thread.lock().unwrap() = Some(h);
        match rrx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => {
                running.store(false, Ordering::SeqCst);
                super::util::log(&format!("microphone: {e}"));
                Err(e)
            }
            Err(RecvTimeoutError::Timeout) => {
                // Still opening; the thread reports it if that fails.
                super::util::log("microphone: slow to open");
                Ok(())
            }
            Err(RecvTimeoutError::Disconnected) => {
                running.store(false, Ordering::SeqCst);
                Err("microphone did not open".into())
            }
        }
    }
    fn stop(&self) {
        if self.running.lock().unwrap().swap(false, Ordering::SeqCst) {
            if let Some(h) = self.thread.lock().unwrap().take() {
                let _ = h.join();
            }
        }
    }
    fn is_open(&self) -> bool {
        self.running.lock().unwrap().load(Ordering::SeqCst)
    }
}

const MIC_BUFS: usize = 6;
const MIC_FRAME: usize = 320; // 20 ms @ 16 kHz

unsafe fn mic_thread(tx: Sender<Ev>, running: Arc<AtomicBool>, ready: Sender<Result<(), String>>, wanted: String) {
    let ev = match CreateEventW(None, false, false, None) {
        Ok(h) => EventHandle(h),
        Err(e) => {
            let _ = ready.send(Err(e.to_string()));
            return;
        }
    };
    // The device can stop delivering audio without an error (the PC slept,
    // a headset disconnected, the default device changed). When no audio
    // has arrived for a while, close it, choose again and open that one.
    let mut opened = false;
    let mut name = None;
    let mut watch = MicWatch::new(Instant::now());
    while running.load(Ordering::SeqCst) {
        match capture(&tx, &running, &ev, &mut watch, &mut opened, &ready, &wanted, &mut name) {
            Ok(()) => break, // stopped normally
            Err(e) if !opened => {
                running.store(false, Ordering::SeqCst);
                if ready.send(Err(e.clone())).is_err() {
                    // Nobody is waiting any more: say it here.
                    super::util::log(&format!("microphone: {e}"));
                    let _ = tx.send(Ev::Mic(MicState::NoAudio, None));
                }
                return;
            }
            Err(e) => {
                super::util::log(&format!("microphone: {e}; opening it again"));
                // Shortly: the device may still be coming back.
                std::thread::sleep(Duration::from_millis(500));
                report(&tx, &mut watch, &name, 0, 0);
            }
        }
    }
}

/// Pass on what the watch concludes from `samples` more samples.
fn report(tx: &Sender<Ev>, watch: &mut MicWatch, name: &Option<String>, samples: usize, peak: u16) {
    if let Some(state) = watch.push(Instant::now(), samples, peak) {
        super::util::log(&format!("microphone {}: {state:?}", name.as_deref().unwrap_or("(default)")));
        let _ = tx.send(Ev::Mic(state, name.clone()));
    }
}

/// The recording devices that are connected and enabled.
pub fn inputs() -> Vec<Input> {
    // COM on a short-lived MTA thread, so the caller's apartment does not
    // matter.
    std::thread::spawn(|| unsafe { list_inputs() }).join().unwrap_or_default()
}

unsafe fn list_inputs() -> Vec<Input> {
    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    let en: Option<IMMDeviceEnumerator> = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok();
    let comm = en.as_ref().and_then(|en| {
        let id = en.GetDefaultAudioEndpoint(eCapture, eCommunications).ok()?.GetId().ok()?;
        let s = id.to_string().ok();
        CoTaskMemFree(Some(id.0 as *const _));
        s
    });
    let default = default_input();
    (0..waveInGetNumDevs())
        .filter_map(|id| {
            let mut caps = WAVEINCAPSW::default();
            if waveInGetDevCapsW(id as usize, &mut caps, std::mem::size_of::<WAVEINCAPSW>() as u32) != 0 {
                return None;
            }
            // waveIn cuts names off at 31 characters and does not say what
            // kind of device it is. The endpoint behind it knows both; if it
            // can't be asked, take the device for a microphone.
            let short = caps.szPname;
            let endpoint = endpoint_id(id);
            let (name, form) = en.as_ref().zip(endpoint.as_ref()).map(|(en, e)| describe(en, e)).unwrap_or_default();
            Some(Input {
                id,
                name: name.unwrap_or_else(|| super::util::from_wide(&short)),
                is_mic: form.is_none_or(|f| [Microphone, Headset, Handset].iter().any(|k| k.0 as u32 == f)),
                default: default == Some(id),
                default_comm: endpoint.is_some() && endpoint == comm,
            })
        })
        .collect()
}

/// The number of Windows' default recording device.
unsafe fn default_input() -> Option<u32> {
    const DRVM_MAPPER_PREFERRED_GET: u32 = 0x2015;
    let (mut id, mut flags) = (u32::MAX, 0u32);
    let mapper = HWAVEIN(WAVE_MAPPER as usize as *mut _);
    let r = waveInMessage(Some(mapper), DRVM_MAPPER_PREFERRED_GET, Some(&mut id as *mut u32 as usize), Some(&mut flags as *mut u32 as usize));
    (r == 0 && id != u32::MAX).then_some(id)
}

/// The audio endpoint behind a waveIn device.
unsafe fn endpoint_id(id: u32) -> Option<String> {
    const DRV_QUERYFUNCTIONINSTANCEID: u32 = 0x811;
    const DRV_QUERYFUNCTIONINSTANCEIDSIZE: u32 = 0x812;
    let dev = Some(HWAVEIN(id as usize as *mut _));
    let mut bytes = 0usize;
    if waveInMessage(dev, DRV_QUERYFUNCTIONINSTANCEIDSIZE, Some(&mut bytes as *mut usize as usize), Some(0)) != 0 || bytes == 0 {
        return None;
    }
    let mut buf = vec![0u16; bytes.div_ceil(2)];
    if waveInMessage(dev, DRV_QUERYFUNCTIONINSTANCEID, Some(buf.as_mut_ptr() as usize), Some(bytes)) != 0 {
        return None;
    }
    Some(super::util::from_wide(&buf)).filter(|s| !s.is_empty())
}

/// An endpoint's full name and form factor.
unsafe fn describe(en: &IMMDeviceEnumerator, endpoint: &str) -> (Option<String>, Option<u32>) {
    let id = super::util::wide(endpoint);
    let Ok(props) = en.GetDevice(super::util::pcw(&id)).and_then(|d| d.OpenPropertyStore(STGM_READ)) else {
        return (None, None);
    };
    // Not BSTR::try_from: Wine lacks the function behind it and aborts.
    let name = props.GetValue(&PKEY_Device_FriendlyName).and_then(|v| PropVariantToStringAlloc(&v)).ok().and_then(|p| {
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.filter(|s| !s.trim().is_empty())
    });
    let form = props.GetValue(&PKEY_AudioEndpoint_FormFactor).ok().and_then(|v| u32::try_from(&v).ok());
    (name, form)
}

/// One capture session. Ok(()) when stopped; Err when the device could not
/// be opened, or went silent and should be reopened.
#[allow(clippy::too_many_arguments)]
unsafe fn capture(tx: &Sender<Ev>, running: &Arc<AtomicBool>, ev: &EventHandle, watch: &mut MicWatch, opened: &mut bool, ready: &Sender<Result<(), String>>, wanted: &str, name: &mut Option<String>) -> Result<(), String> {
    let known = inputs();
    let dev = mic_select::choose(&known, wanted);
    *name = dev.map(|d| d.name.clone());
    let id = dev.map_or(WAVE_MAPPER, |d| d.id);
    let fmt = format(16_000);
    let mut hwi = HWAVEIN::default();
    let mut r = waveInOpen(Some(&mut hwi), id, &fmt, Some(ev.0 .0 as usize), None, CALLBACK_EVENT);
    if r == WAVERR_BADFORMAT && id != WAVE_MAPPER {
        // Not at 16 kHz mono by itself: have Windows convert.
        r = waveInOpen(Some(&mut hwi), id, &fmt, Some(ev.0 .0 as usize), None, CALLBACK_EVENT | WAVE_MAPPED);
    }
    if r != 0 {
        let name = name.as_deref().unwrap_or("no device");
        return Err(format!("waveInOpen failed ({r}, {name}); is a microphone connected and allowed in Privacy settings?"));
    }
    let mut bufs: Vec<Vec<u8>> = (0..MIC_BUFS).map(|_| vec![0u8; MIC_FRAME * 2]).collect();
    let mut hdrs: Box<[WAVEHDR]> = (0..MIC_BUFS).map(|_| WAVEHDR::default()).collect();
    for i in 0..MIC_BUFS {
        hdrs[i].lpData = windows::core::PSTR(bufs[i].as_mut_ptr());
        hdrs[i].dwBufferLength = (MIC_FRAME * 2) as u32;
        waveInPrepareHeader(hwi, &mut hdrs[i], std::mem::size_of::<WAVEHDR>() as u32);
        waveInAddBuffer(hwi, &mut hdrs[i], std::mem::size_of::<WAVEHDR>() as u32);
    }
    waveInStart(hwi);
    if !*opened {
        *opened = true;
        let _ = ready.send(Ok(()));
    }
    watch.reopened(Instant::now());
    let mut acc: Vec<i16> = Vec::with_capacity(MIC_FRAME * 2);
    let mut result = Ok(());
    while running.load(Ordering::SeqCst) {
        WaitForSingleObject(ev.0, 200);
        for h in hdrs.iter_mut() {
            if h.dwFlags & WHDR_DONE != 0 {
                let n = h.dwBytesRecorded as usize / 2;
                let s = std::slice::from_raw_parts(h.lpData.0 as *const i16, n);
                report(tx, watch, name, n, s.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0));
                acc.extend_from_slice(s);
                h.dwFlags &= !WHDR_DONE;
                h.dwBytesRecorded = 0;
                if running.load(Ordering::SeqCst) {
                    waveInAddBuffer(hwi, h, std::mem::size_of::<WAVEHDR>() as u32);
                }
            }
        }
        while acc.len() >= MIC_FRAME {
            let frame: Vec<i16> = acc.drain(..MIC_FRAME).collect();
            if tx.send(Ev::Audio(frame)).is_err() {
                running.store(false, Ordering::SeqCst);
            }
        }
        report(tx, watch, name, 0, 0);
        if watch.stalled(Instant::now()) {
            result = Err("no audio is arriving".into());
            break;
        }
    }
    waveInStop(hwi);
    waveInReset(hwi);
    for h in hdrs.iter_mut() {
        waveInUnprepareHeader(hwi, h, std::mem::size_of::<WAVEHDR>() as u32);
    }
    waveInClose(hwi);
    drop(bufs);
    result
}

// -------------------------------------------------------------- speaker --

enum PlayCmd {
    Pcm(Vec<i16>),
    Mark(u64),
    Stop,
}

pub struct WinSpeaker {
    tx: Sender<PlayCmd>,
    playing: Arc<AtomicBool>,
    level: Arc<AtomicU32>,
}

impl WinSpeaker {
    pub fn new(rate: u32, events: Sender<Ev>) -> Self {
        let (tx, rx) = unbounded();
        let playing = Arc::new(AtomicBool::new(false));
        let level = Arc::new(AtomicU32::new(0));
        let (p, l) = (playing.clone(), level.clone());
        std::thread::Builder::new().name("glide-speaker".into()).spawn(move || unsafe { speaker_thread(rate, rx, events, p, l) }).expect("spawn speaker");
        WinSpeaker { tx, playing, level }
    }
}

impl Speaker for WinSpeaker {
    fn play(&self, pcm: &[i16]) {
        self.playing.store(true, Ordering::SeqCst);
        let _ = self.tx.send(PlayCmd::Pcm(pcm.to_vec()));
    }
    fn mark(&self, id: u64) {
        let _ = self.tx.send(PlayCmd::Mark(id));
    }
    fn stop(&self) {
        self.playing.store(false, Ordering::SeqCst);
        self.level.store(0, Ordering::SeqCst);
        let _ = self.tx.send(PlayCmd::Stop);
    }
    fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::SeqCst))
    }
    fn playing(&self) -> bool {
        self.playing.load(Ordering::SeqCst)
    }
}

struct Queued {
    hdr: Box<WAVEHDR>,
    _data: Vec<i16>,
    end_sample: u64,
    rms: f32,
    mark: Option<u64>,
}

unsafe fn speaker_thread(rate: u32, rx: Receiver<PlayCmd>, events: Sender<Ev>, playing: Arc<AtomicBool>, level: Arc<AtomicU32>) {
    let fmt = format(rate);
    let mut hwo: Option<HWAVEOUT> = None;
    let mut queue: VecDeque<Queued> = VecDeque::new();
    let mut submitted: u64 = 0;
    let mut pending_marks: Vec<u64> = vec![];
    let mut idle_since = Instant::now();
    let mut paused_start: Option<Instant> = None;
    let hsz = std::mem::size_of::<WAVEHDR>() as u32;

    let close = |hwo: &mut Option<HWAVEOUT>, queue: &mut VecDeque<Queued>| {
        if let Some(h) = hwo.take() {
            waveOutReset(h);
            for q in queue.iter_mut() {
                waveOutUnprepareHeader(h, &mut *q.hdr, hsz);
            }
            queue.clear();
            waveOutClose(h);
        }
    };

    loop {
        let cmd = if queue.is_empty() && pending_marks.is_empty() {
            // Close the device after a few idle seconds; block otherwise.
            if hwo.is_some() {
                match rx.recv_timeout(Duration::from_secs(3)) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => {
                        if idle_since.elapsed() >= Duration::from_secs(3) {
                            close(&mut hwo, &mut queue);
                            submitted = 0;
                        }
                        None
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            } else {
                match rx.recv() {
                    Ok(c) => Some(c),
                    Err(_) => break,
                }
            }
        } else {
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(c) => Some(c),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        };
        match cmd {
            Some(PlayCmd::Pcm(pcm)) => {
                if hwo.is_none() {
                    let mut h = HWAVEOUT::default();
                    if waveOutOpen(Some(&mut h), WAVE_MAPPER, &fmt, None, None, CALLBACK_NULL) != 0 {
                        playing.store(false, Ordering::SeqCst);
                        continue;
                    }
                    hwo = Some(h);
                    submitted = 0;
                }
                let h = hwo.unwrap();
                if queue.is_empty() {
                    // Pre-buffer ~120 ms before starting, to avoid a stutter
                    // on the first syllable.
                    waveOutPause(h);
                    paused_start = Some(Instant::now());
                }
                let rms = glide_core::vad::rms(&pcm);
                let mut data = pcm;
                let mut hdr = Box::new(WAVEHDR { lpData: windows::core::PSTR(data.as_mut_ptr() as *mut u8), dwBufferLength: (data.len() * 2) as u32, ..Default::default() });
                waveOutPrepareHeader(h, &mut *hdr, hsz);
                waveOutWrite(h, &mut *hdr, hsz);
                submitted += data.len() as u64;
                queue.push_back(Queued { hdr, _data: data, end_sample: submitted, rms, mark: None });
            }
            Some(PlayCmd::Mark(id)) => {
                if let Some(last) = queue.back_mut() {
                    last.mark = Some(id);
                } else {
                    pending_marks.push(id);
                }
            }
            Some(PlayCmd::Stop) => {
                if let Some(h) = hwo {
                    waveOutReset(h);
                    for q in queue.iter_mut() {
                        waveOutUnprepareHeader(h, &mut *q.hdr, hsz);
                    }
                }
                queue.clear();
                pending_marks.clear();
                submitted = 0;
                paused_start = None;
                if let Some(h) = hwo {
                    waveOutRestart(h);
                }
            }
            None => {}
        }
        if let (Some(h), Some(t)) = (hwo, paused_start) {
            let queued: u64 = queue.iter().map(|q| q.hdr.dwBufferLength as u64 / 2).sum();
            if queued >= rate as u64 * 120 / 1000 || t.elapsed() > Duration::from_millis(120) {
                waveOutRestart(h);
                paused_start = None;
            }
        }
        // Reap finished buffers, fire marks, publish level.
        if let Some(h) = hwo {
            while let Some(front) = queue.front() {
                if front.hdr.dwFlags & WHDR_DONE == 0 {
                    break;
                }
                let mut q = queue.pop_front().unwrap();
                waveOutUnprepareHeader(h, &mut *q.hdr, hsz);
                if let Some(id) = q.mark {
                    let _ = events.send(Ev::SpeakerMark(id));
                }
            }
            let mut t = MMTIME { wType: TIME_SAMPLES, ..Default::default() };
            waveOutGetPosition(h, &mut t, std::mem::size_of::<MMTIME>() as u32);
            let pos = t.u.sample as u64;
            let lv = queue.iter().find(|q| q.end_sample > pos).map(|q| q.rms).unwrap_or(0.0);
            level.store(lv.to_bits(), Ordering::SeqCst);
        }
        for id in pending_marks.drain(..) {
            let _ = events.send(Ev::SpeakerMark(id));
        }
        let busy = !queue.is_empty();
        if !busy {
            if playing.load(Ordering::SeqCst) {
                idle_since = Instant::now(); // busy -> idle transition
            }
            level.store(0, Ordering::SeqCst);
        }
        playing.store(busy, Ordering::SeqCst);
    }
    close(&mut hwo, &mut queue);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a PC with a microphone: `cargo test -p glide-app real_mic --
    /// --ignored --nocapture`. Set GLIDE_TEST_MIC to try one device by name.
    #[test]
    #[ignore]
    fn real_mic_delivers_audio() {
        let t = Instant::now();
        let known = inputs();
        println!("listed in {:?}", t.elapsed());
        for i in &known {
            println!("  {i:?}");
        }
        let wanted = std::env::var("GLIDE_TEST_MIC").unwrap_or_default();
        let want = mic_select::choose(&known, &wanted).expect("a recording device").name.clone();
        println!("chosen: {want}");
        let (tx, rx) = unbounded();
        let mic = WinMic::new(tx);
        mic.choose(&wanted);
        let t = Instant::now();
        mic.start().unwrap();
        let (mut frames, mut peak, mut first) = (0, 0, None);
        while t.elapsed() < Duration::from_secs(8) {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(Ev::Audio(f)) => {
                    first.get_or_insert(t.elapsed());
                    frames += 1;
                    peak = f.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0).max(peak);
                }
                Ok(Ev::Mic(state, name)) => {
                    println!("{state:?}: {name:?}");
                    assert_eq!(name.as_deref(), Some(want.as_str()));
                }
                _ => {}
            }
        }
        mic.stop();
        println!("first audio after {first:?}, {frames} frames, peak {peak}");
        assert!(frames > 300, "{frames} frames of 20 ms in 8 s");
    }
}
