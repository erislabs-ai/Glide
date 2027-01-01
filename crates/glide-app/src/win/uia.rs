//! UI Automation, on its own thread with timeouts: a hung application can
//! block UIA calls for seconds, and Glide must never stall on one.

use crossbeam_channel::{bounded, unbounded, Sender};
use glide_core::geometry::Rect;
use std::sync::OnceLock;
use std::time::Duration;
use windows::Win32::Foundation::POINT;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::{CUIAutomation, IUIAutomation};

use glide_core::responsive::FocusPrivacy;

/// Small, focused safety probes. Bulk control scans run on their own
/// worker (`bulk`), so a slow scan never delays a password check.
enum Req {
    NameAt(i32, i32, Sender<Option<String>>),
    FocusedPassword(Sender<FocusPrivacy>),
    /// Remember the focused element for typing action `id`, if it is a
    /// focusable, non-password field.
    BindFocus(u64, Sender<glide_core::agent::FocusBind>),
    /// Is focus still on the element bound for `id`?
    CheckFocus(u64, std::sync::mpsc::SyncSender<glide_core::agent::FocusCheck>),
}

/// One focus probe at a time: a stalled provider cannot build a backlog.
static PROBE_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn worker() -> &'static Sender<Req> {
    static TX: OnceLock<Sender<Req>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = unbounded::<Req>();
        std::thread::Builder::new()
            .name("glide-uia".into())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let uia: Option<IUIAutomation> = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok();
                // The element bound for the current typing action only.
                let mut bound: Option<(u64, windows::Win32::UI::Accessibility::IUIAutomationElement)> = None;
                let cache = uia.as_ref().and_then(|u| {
                    let r = u.CreateCacheRequest().ok()?;
                    r.AddProperty(windows::Win32::UI::Accessibility::UIA_IsPasswordPropertyId).ok()?;
                    r.AddProperty(windows::Win32::UI::Accessibility::UIA_IsKeyboardFocusablePropertyId).ok()?;
                    Some(r)
                });
                for req in rx.iter() {
                    match req {
                        Req::BindFocus(id, reply) => {
                            use glide_core::agent::{FocusBind, FocusCheck};
                            bound = None;
                            // Verified before the first character: a focusable,
                            // non-password field. Any failed read is Unknown.
                            let r = match (uia.as_ref(), cache.as_ref()) {
                                (Some(u), Some(c)) => match u.GetFocusedElementBuildCache(c) {
                                    Ok(f) => match (f.CachedIsPassword(), f.CachedIsKeyboardFocusable()) {
                                        (Ok(pw), _) if pw.as_bool() => FocusBind::Refused(FocusCheck::Protected),
                                        (Ok(_), Ok(fo)) if fo.as_bool() => {
                                            bound = Some((id, f));
                                            FocusBind::Bound(id)
                                        }
                                        _ => FocusBind::Refused(FocusCheck::Unknown),
                                    },
                                    Err(_) => FocusBind::Refused(FocusCheck::Unknown),
                                },
                                _ => FocusBind::Refused(FocusCheck::Unknown),
                            };
                            let _ = reply.send(r);
                        }
                        Req::CheckFocus(id, reply) => {
                            use glide_core::agent::FocusCheck;
                            let r = match (uia.as_ref(), cache.as_ref(), bound.as_ref()) {
                                (Some(u), Some(c), Some((bid, be))) if *bid == id => match u.GetFocusedElementBuildCache(c) {
                                    Ok(f) => match f.CachedIsPassword() {
                                        Ok(pw) if pw.as_bool() => FocusCheck::Protected,
                                        // A missing password property is not "no".
                                        Err(_) => FocusCheck::Unknown,
                                        Ok(_) => match u.CompareElements(be, &f) {
                                            Ok(b) if b.as_bool() => FocusCheck::Same,
                                            Ok(_) => FocusCheck::Different,
                                            Err(_) => FocusCheck::Unknown,
                                        },
                                    },
                                    Err(_) => FocusCheck::Unknown,
                                },
                                _ => FocusCheck::Unknown,
                            };
                            PROBE_BUSY.store(false, std::sync::atomic::Ordering::SeqCst);
                            let _ = reply.send(r);
                        }
                        Req::NameAt(x, y, reply) => {
                            let name = uia.as_ref().and_then(|u| u.ElementFromPoint(POINT { x, y }).ok()).and_then(|e| e.CurrentName().ok()).map(|b| String::from_utf16_lossy(&b)).filter(|s| !s.trim().is_empty());
                            let _ = reply.send(name);
                        }
                        Req::FocusedPassword(reply) => {
                            // Three answers: only a definite "not a password
                            // field" is Clear; any failure is Unknown.
                            let r = match uia.as_ref().map(|u| u.GetFocusedElement()) {
                                Some(Ok(e)) => match e.CurrentIsPassword() {
                                    Ok(b) if !b.as_bool() => FocusPrivacy::Clear,
                                    Ok(_) => match e.CurrentBoundingRectangle() {
                                        Ok(rc) => FocusPrivacy::Protected([rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top]),
                                        Err(_) => FocusPrivacy::Unknown,
                                    },
                                    Err(_) => FocusPrivacy::Unknown,
                                },
                                _ => FocusPrivacy::Unknown,
                            };
                            let _ = reply.send(r);
                        }
                    }
                }
            })
            .expect("spawn uia");
        tx
    })
}

/// Start a name lookup now and collect it later (same 250 ms budget,
/// counted from the start), so it can overlap the pointer glide.
pub fn name_at_async(x: i32, y: i32) -> Box<dyn FnOnce() -> Option<String> + Send> {
    let (tx, rx) = bounded(1);
    let sent = worker().send(Req::NameAt(x, y, tx)).is_ok();
    let deadline = std::time::Instant::now() + Duration::from_millis(250);
    Box::new(move || {
        if !sent {
            return None;
        }
        rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())).ok().flatten()
    })
}

/// Start the password-field check now and collect it later (150 ms budget
/// from the start), so it can overlap the screen grab. A timeout is Unknown.
pub fn focus_privacy_async() -> Box<dyn FnOnce() -> FocusPrivacy + Send> {
    let (tx, rx) = bounded(1);
    let sent = worker().send(Req::FocusedPassword(tx)).is_ok();
    let deadline = std::time::Instant::now() + Duration::from_millis(150);
    Box::new(move || {
        if !sent {
            return FocusPrivacy::Unknown;
        }
        rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())).unwrap_or(FocusPrivacy::Unknown)
    })
}

/// Bind the focused field for typing action `id` (200 ms budget; a timeout
/// refuses: nothing is typed into an unverified field).
pub fn bind_focus(id: u64) -> glide_core::agent::FocusBind {
    use glide_core::agent::{FocusBind, FocusCheck};
    let (tx, rx) = bounded(1);
    if worker().send(Req::BindFocus(id, tx)).is_err() {
        return FocusBind::Refused(FocusCheck::Unknown);
    }
    rx.recv_timeout(Duration::from_millis(200)).unwrap_or(FocusBind::Refused(FocusCheck::Unknown))
}

/// Is focus still on the element bound for `id`? One request, one absolute
/// deadline (200 ms, queue time included): a slow read may still count
/// within it; a late answer is dropped with the receiver. A probe still
/// running from before means Unknown.
pub fn check_focus(id: u64) -> glide_core::agent::FocusCheck {
    use std::sync::atomic::Ordering;
    let start = std::time::Instant::now();
    if PROBE_BUSY.swap(true, Ordering::SeqCst) {
        return glide_core::agent::FocusCheck::Unknown;
    }
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    if worker().send(Req::CheckFocus(id, tx)).is_err() {
        PROBE_BUSY.store(false, Ordering::SeqCst);
        return glide_core::agent::FocusCheck::Unknown;
    }
    glide_core::agent::await_focus(&rx, start, Duration::from_millis(200))
}

/// The password-field check with its own budget (a retry after Unknown).
pub fn focus_privacy(budget_ms: u64) -> FocusPrivacy {
    let (tx, rx) = bounded(1);
    if worker().send(Req::FocusedPassword(tx)).is_err() {
        return FocusPrivacy::Unknown;
    }
    rx.recv_timeout(Duration::from_millis(budget_ms)).unwrap_or(FocusPrivacy::Unknown)
}

/// The bulk worker: one scan at a time, one waiting request at most
/// (a newer one replaces nothing; it is simply refused while busy).
fn bulk() -> &'static Sender<Sender<Vec<glide_core::resolve::Item>>> {
    static TX: OnceLock<Sender<Sender<Vec<glide_core::resolve::Item>>>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = bounded::<Sender<Vec<glide_core::resolve::Item>>>(1);
        std::thread::Builder::new()
            .name("glide-uia-scan".into())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let uia: Option<IUIAutomation> = CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok();
                for reply in rx.iter() {
                    let _ = reply.send(uia.as_ref().map(|u| controls_in_front(u)).unwrap_or_default());
                }
            })
            .expect("spawn uia scan");
        tx
    })
}

const MAX_CONTROLS: usize = 120;

/// Named, visible, actionable controls in the window in front, with ids
/// scoped to that window ("w<hwnd>:<role>:<n>:<name>"), list position among
/// siblings of the same role, and boxes in physical desktop pixels.
unsafe fn controls_in_front(u: &IUIAutomation) -> Vec<glide_core::resolve::Item> {
    use windows::Win32::UI::Accessibility::*;
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let fg = GetForegroundWindow();
    if fg.0.is_null() {
        return vec![];
    }
    let Ok(root) = u.ElementFromHandle(fg) else { return vec![] };
    let kinds = [
        (UIA_ButtonControlTypeId, "button"),
        (UIA_ListItemControlTypeId, "option"),
        (UIA_MenuItemControlTypeId, "menuitem"),
        (UIA_TabItemControlTypeId, "tab"),
        (UIA_HyperlinkControlTypeId, "link"),
        (UIA_RadioButtonControlTypeId, "radio"),
        (UIA_CheckBoxControlTypeId, "checkbox"),
        (UIA_TreeItemControlTypeId, "treeitem"),
    ];
    let mut cond: Option<IUIAutomationCondition> = None;
    for (id, _) in kinds {
        let Ok(c) = u.CreatePropertyCondition(UIA_ControlTypePropertyId, &windows::Win32::System::Variant::VARIANT::from(id.0)) else { continue };
        cond = Some(match cond {
            None => c,
            Some(prev) => match u.CreateOrCondition(&prev, &c) {
                Ok(o) => o,
                Err(_) => prev,
            },
        });
    }
    let Some(cond) = cond else { return vec![] };
    // One round trip: the properties come back cached with the results
    // (no per-element cross-process calls, no parent walks).
    let Ok(req) = u.CreateCacheRequest() else { return vec![] };
    for p in [UIA_NamePropertyId, UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId, UIA_IsOffscreenPropertyId] {
        let _ = req.AddProperty(p);
    }
    let _ = req.SetTreeScope(TreeScope_Element);
    let Ok(all) = root.FindAllBuildCache(TreeScope_Descendants, &cond, &req) else { return vec![] };
    let n = all.Length().unwrap_or(0).min(400);
    let mut out: Vec<(glide_core::resolve::Item, String)> = vec![];
    for i in 0..n {
        let Ok(e) = all.GetElement(i) else { continue };
        if e.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(true) {
            continue;
        }
        let name = e.CachedName().map(|b| String::from_utf16_lossy(&b)).unwrap_or_default();
        let Ok(rc) = e.CachedBoundingRectangle() else { continue };
        if name.trim().is_empty() || rc.right <= rc.left || rc.bottom <= rc.top {
            continue;
        }
        let ct = e.CachedControlType().unwrap_or_default();
        let role = kinds.iter().find(|(k, _)| *k == ct).map(|(_, r)| *r).unwrap_or("button");
        // Lists by geometry: tabs share a row, other lists a column.
        let parent = if role == "tab" { format!("row{}", rc.top / 16) } else { format!("{role}@col{}", rc.left / 16) };
        out.push((
            glide_core::resolve::Item {
                id: String::new(),
                name: name.trim().to_string(),
                role: role.into(),
                color: None,
                rect: Some([rc.left as f64, rc.top as f64, (rc.right - rc.left) as f64, (rc.bottom - rc.top) as f64]),
                parent: Some(parent.clone()),
                ordinal: None,
            },
            parent,
        ));
        if out.len() >= MAX_CONTROLS {
            break;
        }
    }
    glide_core::resolve::number_siblings(&mut out.into_iter().map(|(i, _)| i).collect::<Vec<_>>(), fg.0 as usize as u64)
}

/// Controls in the window in front (400 ms budget). Empty when the scan
/// worker is still busy, on timeout, or when the list was cut at the cap
/// (an incomplete list must not be used to count or verify anything).
pub fn controls() -> Vec<glide_core::resolve::Item> {
    let (tx, rx) = bounded(1);
    if bulk().try_send(tx).is_err() {
        return vec![];
    }
    let v = rx.recv_timeout(Duration::from_millis(400)).unwrap_or_default();
    if v.len() >= MAX_CONTROLS {
        return vec![];
    }
    v
}

/// Accessible name of the element at a desktop point (250 ms budget).
pub fn name_at(x: i32, y: i32) -> Option<String> {
    let (tx, rx) = bounded(1);
    worker().send(Req::NameAt(x, y, tx)).ok()?;
    rx.recv_timeout(Duration::from_millis(250)).ok().flatten()
}


