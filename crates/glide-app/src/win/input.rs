//! Mouse and keyboard through SendInput. Absolute coordinates are mapped onto
//! the whole virtual desktop, so multi-monitor layouts with negative origins
//! work. Input to elevated windows is blocked by Windows (UIPI) and Glide does
//! not try to get around that.

use super::util::virtual_desktop;
use glide_core::actions::{Action, Button, ScrollDir};
use glide_core::cancel::CancelToken;
use glide_core::geometry::{to_sendinput_absolute, CoordMap};
use glide_core::keys::{is_extended, Combo, KeyCode};
use std::time::Duration;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

fn send(inputs: &[INPUT]) -> Result<(), String> {
    if inputs.is_empty() {
        return Ok(());
    }
    let n = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if n as usize != inputs.len() {
        return Err("Windows blocked the input (the target window may be running as administrator).".into());
    }
    Ok(())
}

/// Tap an unassigned virtual key (0xE8) so a lone Alt/Win press that was
/// part of Glide's hotkey is not seen by the focused app as "Alt alone",
/// which activates its menu (and can drop a browser out of fullscreen video).
pub fn mask_modifier_release() {
    let k = |up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0xE8), wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, time: 0, dwExtraInfo: 0 } },
    };
    let _ = send(&[k(false), k(true)]);
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn key_vk(vk: u16, up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    if is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

fn key_unicode(unit: u16, up: bool) -> INPUT {
    let mut flags = KEYEVENTF_UNICODE;
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: unit, dwFlags: flags, time: 0, dwExtraInfo: 0 } } }
}

pub fn cursor_pos() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

fn abs_move(x: i32, y: i32) -> INPUT {
    let (nx, ny) = to_sendinput_absolute(x, y, virtual_desktop());
    mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, nx, ny, 0)
}

/// Move the real cursor to (x, y), gliding over `glide_ms` with ease-out so the
/// user can follow what Glide is doing.
pub fn move_to(x: i32, y: i32, glide_ms: u32, cancel: &CancelToken) -> Result<(), String> {
    let (sx, sy) = cursor_pos();
    let dist = (((x - sx) as f64).powi(2) + ((y - sy) as f64).powi(2)).sqrt();
    let steps = if glide_ms == 0 || dist < 6.0 { 1 } else { (glide_ms / 16).clamp(2, 12) };
    for i in 1..=steps {
        if cancel.is_cancelled() {
            return Err("Cancelled.".into());
        }
        let t = i as f64 / steps as f64;
        let e = 1.0 - (1.0 - t).powi(3);
        let px = sx as f64 + (x - sx) as f64 * e;
        let py = sy as f64 + (y - sy) as f64 * e;
        send(&[abs_move(px.round() as i32, py.round() as i32)])?;
        if i < steps {
            std::thread::sleep(Duration::from_millis((glide_ms / steps) as u64));
        }
    }
    Ok(())
}

fn mods_down(mods: &[u16]) -> Vec<INPUT> {
    mods.iter().map(|&m| key_vk(m, false)).collect()
}
fn mods_up(mods: &[u16]) -> Vec<INPUT> {
    mods.iter().rev().map(|&m| key_vk(m, true)).collect()
}

fn button_flags(b: Button) -> (MOUSE_EVENT_FLAGS, MOUSE_EVENT_FLAGS) {
    match b {
        Button::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
        Button::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
        Button::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    }
}

pub fn press_combo(c: &Combo, repeat: u32, cancel: &CancelToken) -> Result<(), String> {
    for _ in 0..repeat.max(1) {
        if cancel.is_cancelled() {
            return Err("Cancelled.".into());
        }
        let mut v = mods_down(&c.mods);
        match c.key {
            Some(KeyCode::Vk(vk)) => {
                v.push(key_vk(vk, false));
                v.push(key_vk(vk, true));
            }
            Some(KeyCode::Unicode(ch)) => {
                let mut b = [0u16; 2];
                for u in ch.encode_utf16(&mut b) {
                    v.push(key_unicode(*u, false));
                    v.push(key_unicode(*u, true));
                }
            }
            None => {}
        }
        v.extend(mods_up(&c.mods));
        send(&v)?;
        if repeat > 1 {
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    Ok(())
}

/// Type literal text. Newlines become Enter, tabs become Tab; everything else
/// is sent as Unicode so any keyboard layout and any language works.
pub fn type_text(text: &str, cancel: &CancelToken) -> Result<(), String> {
    let mut batch: Vec<INPUT> = Vec::with_capacity(64);
    let flush = |b: &mut Vec<INPUT>| -> Result<(), String> {
        send(b)?;
        b.clear();
        // Small pause between bursts: some apps (and old machines) drop input
        // that arrives faster than their message loop drains it.
        std::thread::sleep(Duration::from_millis(4));
        Ok(())
    };
    for ch in text.chars() {
        if cancel.is_cancelled() {
            return Err("Cancelled.".into());
        }
        match ch {
            '\n' => {
                batch.push(key_vk(0x0D, false));
                batch.push(key_vk(0x0D, true));
            }
            '\r' => {}
            '\t' => {
                batch.push(key_vk(0x09, false));
                batch.push(key_vk(0x09, true));
            }
            c => {
                let mut b = [0u16; 2];
                for u in c.encode_utf16(&mut b) {
                    batch.push(key_unicode(*u, false));
                    batch.push(key_unicode(*u, true));
                }
            }
        }
        if batch.len() >= 48 {
            flush(&mut batch)?;
        }
    }
    flush(&mut batch)
}

/// Execute a computer-use action at desktop coordinates.
pub fn perform(a: &Action, map: &CoordMap, glide_ms: u32, cancel: &CancelToken) -> Result<(), String> {
    let pt = |p: (f64, f64)| map.to_desktop(p.0, p.1);
    match a {
        Action::Click { button, count, at, mods } => {
            if let Some(p) = at {
                let (x, y) = pt(*p)?;
                move_to(x, y, glide_ms, cancel)?;
            }
            if cancel.is_cancelled() {
                return Err("Cancelled.".into());
            }
            let (down, up) = button_flags(*button);
            let mut v = mods_down(mods);
            // Multi-clicks go out in one SendInput call: same position, well
            // inside the system double-click time.
            for _ in 0..*count {
                v.push(mouse(down, 0, 0, 0));
                v.push(mouse(up, 0, 0, 0));
            }
            v.extend(mods_up(mods));
            send(&v)
        }
        Action::Drag { from, to, mods } => {
            let (fx, fy) = pt(*from)?;
            let (tx, ty) = pt(*to)?;
            move_to(fx, fy, glide_ms, cancel)?;
            let mut v = mods_down(mods);
            v.push(mouse(MOUSEEVENTF_LEFTDOWN, 0, 0, 0));
            send(&v)?;
            std::thread::sleep(Duration::from_millis(40));
            let r = move_to(tx, ty, glide_ms.max(180), cancel);
            std::thread::sleep(Duration::from_millis(30));
            let mut v = vec![mouse(MOUSEEVENTF_LEFTUP, 0, 0, 0)];
            v.extend(mods_up(mods));
            send(&v)?;
            r
        }
        Action::MouseMove { to } => {
            let (x, y) = pt(*to)?;
            move_to(x, y, glide_ms, cancel)
        }
        Action::MouseDown => send(&[mouse(MOUSEEVENTF_LEFTDOWN, 0, 0, 0)]),
        Action::MouseUp => send(&[mouse(MOUSEEVENTF_LEFTUP, 0, 0, 0)]),
        Action::Scroll { dir, amount, at, mods } => {
            if let Some(p) = at {
                let (x, y) = pt(*p)?;
                move_to(x, y, glide_ms / 2, cancel)?;
            }
            let (flag, sign) = match dir {
                ScrollDir::Up => (MOUSEEVENTF_WHEEL, 1),
                ScrollDir::Down => (MOUSEEVENTF_WHEEL, -1),
                ScrollDir::Right => (MOUSEEVENTF_HWHEEL, 1),
                ScrollDir::Left => (MOUSEEVENTF_HWHEEL, -1),
            };
            let mut v = mods_down(mods);
            for _ in 0..*amount {
                v.push(mouse(flag, 0, 0, sign * 120));
            }
            v.extend(mods_up(mods));
            send(&v)
        }
        Action::Type { text } => type_text(text, cancel),
        Action::Key { combo, repeat, .. } => press_combo(combo, *repeat, cancel),
        Action::HoldKey { combo, secs, .. } => {
            let mut v = mods_down(&combo.mods);
            if let Some(KeyCode::Vk(vk)) = combo.key {
                v.push(key_vk(vk, false));
            }
            send(&v)?;
            let until = std::time::Instant::now() + Duration::from_secs_f64(*secs);
            while std::time::Instant::now() < until && !cancel.is_cancelled() {
                std::thread::sleep(Duration::from_millis(20));
            }
            let mut v = vec![];
            if let Some(KeyCode::Vk(vk)) = combo.key {
                v.push(key_vk(vk, true));
            }
            v.extend(mods_up(&combo.mods));
            send(&v)
        }
        Action::Screenshot | Action::Zoom { .. } | Action::CursorPosition | Action::Wait { .. } => Ok(()),
    }
}
