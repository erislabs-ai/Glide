//! Windows built-in voices (SAPI) as an offline, zero-cost fallback.

use crate::platform::LocalVoice;
use super::util::wide;
use crossbeam_channel::{unbounded, Sender};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use windows::Win32::Media::Speech::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};

enum Cmd {
    Say(String),
    Stop,
}

pub struct Sapi {
    tx: Sender<Cmd>,
    speaking: Arc<AtomicBool>,
}

impl Sapi {
    pub fn new() -> Option<Sapi> {
        let (tx, rx) = unbounded::<Cmd>();
        let speaking = Arc::new(AtomicBool::new(false));
        let sp = speaking.clone();
        let (ok_tx, ok_rx) = unbounded::<bool>();
        std::thread::Builder::new()
            .name("glide-sapi".into())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let voice: ISpVoice = match CoCreateInstance(&SpVoice, None, CLSCTX_ALL) {
                    Ok(v) => v,
                    Err(_) => {
                        let _ = ok_tx.send(false);
                        return;
                    }
                };
                let _ = ok_tx.send(true);
                loop {
                    let cmd = if sp.load(Ordering::SeqCst) { rx.recv_timeout(Duration::from_millis(40)).ok() } else { rx.recv().ok() };
                    match cmd {
                        Some(Cmd::Say(t)) => {
                            let w = wide(&t);
                            let _ = voice.Speak(windows::core::PCWSTR(w.as_ptr()), (SPF_ASYNC.0 | SPF_IS_NOT_XML.0) as u32, None);
                            sp.store(true, Ordering::SeqCst);
                        }
                        Some(Cmd::Stop) => {
                            let w = wide("");
                            let _ = voice.Speak(windows::core::PCWSTR(w.as_ptr()), (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0) as u32, None);
                            sp.store(false, Ordering::SeqCst);
                        }
                        None => {
                            if rx.is_empty() && voice.WaitUntilDone(0).is_ok_and(|_| true) {
                                let mut st = SPVOICESTATUS::default();
                                if voice.GetStatus(&mut st, std::ptr::null_mut()).is_ok() && st.dwRunningState != SPRS_IS_SPEAKING.0 as u32 {
                                    sp.store(false, Ordering::SeqCst);
                                }
                            }
                        }
                    }
                }
            })
            .ok()?;
        if ok_rx.recv_timeout(Duration::from_secs(3)).unwrap_or(false) {
            Some(Sapi { tx, speaking })
        } else {
            None
        }
    }
}

impl LocalVoice for Sapi {
    fn speak(&self, text: &str) {
        self.speaking.store(true, Ordering::SeqCst);
        let _ = self.tx.send(Cmd::Say(text.to_string()));
    }
    fn stop(&self) {
        self.speaking.store(false, Ordering::SeqCst);
        let _ = self.tx.send(Cmd::Stop);
    }
    fn speaking(&self) -> bool {
        self.speaking.load(Ordering::SeqCst)
    }
}
