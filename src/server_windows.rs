//! Controlled side on Windows: the main screen through DXGI duplication, H.264 with openh264,
//! input through SendInput. Same pipes as the Linux server: FLV out, 5-byte messages in.

use crate::client::evdev;
use crate::net::refuse_file;
use crate::{BUTTON, KEY, MOTION, RELEASE, SCROLL};
use openh264::OpenH264API;
use openh264::encoder::{BitRate, Complexity, Encoder, EncoderConfig, FrameRate, RateControlMode, UsageType};
use openh264::formats::{BgraSliceU8, YUVBuffer};
use std::collections::HashSet;
use std::error::Error;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

type Res<T> = Result<T, Box<dyn Error>>;

const FPS: u32 = 60;

struct Screen {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: IDXGIOutput1,
    duplication: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    w: usize,
    h: usize,
}

impl Screen {
    /// The main screen: the one whose top left corner is at 0, 0, which is what SendInput aims at.
    fn open() -> Res<Screen> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let mut a = 0;
            while let Ok(adapter) = factory.EnumAdapters1(a) {
                let mut o = 0;
                while let Ok(output) = adapter.EnumOutputs(o) {
                    let desc = output.GetDesc()?;
                    let r = desc.DesktopCoordinates;
                    if desc.AttachedToDesktop.as_bool() && r.left == 0 && r.top == 0 {
                        let (mut device, mut context) = (None, None);
                        D3D11CreateDevice(
                            &adapter,
                            D3D_DRIVER_TYPE_UNKNOWN,
                            HMODULE::default(),
                            D3D11_CREATE_DEVICE_FLAG(0),
                            None,
                            D3D11_SDK_VERSION,
                            Some(&mut device),
                            None,
                            Some(&mut context),
                        )?;
                        let (device, context) = (device.ok_or("D3D11")?, context.ok_or("D3D11")?);
                        let output: IDXGIOutput1 = output.cast()?;
                        let duplication = output.DuplicateOutput(&device)?;
                        let mode = duplication.GetDesc().ModeDesc;
                        let (w, h) = (mode.Width as usize, mode.Height as usize);
                        let texture = D3D11_TEXTURE2D_DESC {
                            Width: mode.Width,
                            Height: mode.Height,
                            MipLevels: 1,
                            ArraySize: 1,
                            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            Usage: D3D11_USAGE_STAGING,
                            BindFlags: 0,
                            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                            MiscFlags: 0,
                        };
                        let mut staging = None;
                        device.CreateTexture2D(&texture, None, Some(&mut staging))?;
                        let staging = staging.ok_or("no texture")?;
                        return Ok(Screen { device, context, output, duplication, staging, w, h });
                    }
                    o += 1;
                }
                a += 1;
            }
            Err("no main screen".into())
        }
    }

    /// Waits for the next change and copies it into `bgra` (even size, rows packed).
    /// Ok(false) = nothing changed within the wait.
    fn next(&mut self, bgra: &mut Vec<u8>, wait: Duration) -> Res<bool> {
        unsafe {
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            match self.duplication.AcquireNextFrame(wait.as_millis() as u32, &mut info, &mut resource) {
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(false),
                // A UAC prompt, a lock screen or a mode change: wait, then take the screen again.
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                    std::thread::sleep(Duration::from_millis(200));
                    if let Ok(duplication) = self.output.DuplicateOutput(&self.device) {
                        let mode = duplication.GetDesc().ModeDesc;
                        if (mode.Width as usize, mode.Height as usize) != (self.w, self.h) {
                            return Err("the screen resolution changed, connect again".into());
                        }
                        self.duplication = duplication;
                    }
                    return Ok(false);
                }
                other => other?,
            }
            // Only the mouse moved: nothing to send, the viewer draws its own cursor.
            let changed = info.LastPresentTime != 0;
            if changed {
                let texture: ID3D11Texture2D = resource.ok_or("no image")?.cast()?;
                self.context.CopyResource(&self.staging, &texture);
            }
            self.duplication.ReleaseFrame()?;
            if !changed {
                return Ok(false);
            }
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            let (w, h) = (self.w & !1, self.h & !1);
            bgra.clear();
            for y in 0..h {
                let row = std::slice::from_raw_parts((map.pData as *const u8).add(y * map.RowPitch as usize), w * 4);
                bgra.extend_from_slice(row);
            }
            self.context.Unmap(&self.staging, 0);
            Ok(true)
        }
    }
}

/// Writes H.264 access units as FLV tags, the format the viewer reads.
struct Flv<W: Write> {
    out: W,
    start: Instant,
    sent_sets: Option<(Vec<u8>, Vec<u8>)>,
}

impl<W: Write> Flv<W> {
    fn new(mut out: W) -> std::io::Result<Self> {
        out.write_all(b"FLV\x01\x01\0\0\0\x09\0\0\0\0")?;
        Ok(Flv { out, start: Instant::now(), sent_sets: None })
    }

    fn tag(&mut self, body: &[u8]) -> std::io::Result<()> {
        let size = (body.len() as u32).to_be_bytes();
        let time = (self.start.elapsed().as_millis() as u32).to_be_bytes();
        let mut tag = vec![9, size[1], size[2], size[3], time[1], time[2], time[3], time[0], 0, 0, 0];
        tag.extend(body);
        tag.extend((11 + body.len() as u32).to_be_bytes());
        self.out.write_all(&tag)?;
        self.out.flush()
    }

    /// `nals` without start codes.
    fn frame(&mut self, nals: &[&[u8]]) -> std::io::Result<()> {
        let kind = |nal: &&[u8]| nal.first().map_or(0, |b| b & 31);
        let sps = nals.iter().find(|n| kind(n) == 7);
        let pps = nals.iter().find(|n| kind(n) == 8);
        if let (Some(sps), Some(pps)) = (sps, pps)
            && sps.len() >= 4
            && self.sent_sets.as_ref() != Some(&(sps.to_vec(), pps.to_vec()))
        {
            let mut body = vec![0x17, 0, 0, 0, 0, 1, sps[1], sps[2], sps[3], 0xFF, 0xE1];
            body.extend((sps.len() as u16).to_be_bytes());
            body.extend(*sps);
            body.push(1);
            body.extend((pps.len() as u16).to_be_bytes());
            body.extend(*pps);
            self.tag(&body)?;
            self.sent_sets = Some((sps.to_vec(), pps.to_vec()));
        }
        let key = nals.iter().any(|n| kind(n) == 5);
        let mut body = vec![if key { 0x17 } else { 0x27 }, 1, 0, 0, 0];
        for nal in nals.iter().filter(|n| !matches!(kind(n), 7 | 8)) {
            body.extend((nal.len() as u32).to_be_bytes());
            body.extend(*nal);
        }
        if body.len() > 5 { self.tag(&body) } else { Ok(()) }
    }
}

fn strip_start_code(nal: &[u8]) -> &[u8] {
    let zeros = nal.iter().take_while(|b| **b == 0).count();
    if zeros >= 2 && nal.get(zeros) == Some(&1) { &nal[zeros + 1..] } else { nal }
}

struct Input {
    keys: HashSet<u16>,
    buttons: HashSet<u16>,
}

fn send_input(input: INPUT) {
    unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
}

fn mouse(dx: i32, dy: i32, data: i32, flags: u32) {
    send_input(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    });
}

/// evdev code back to a Windows scancode and its extended flag.
fn scancode(code: u16) -> Option<(u16, bool)> {
    (1..0x80u32).flat_map(|s| [(s, false), (s, true)]).find(|&(s, e)| evdev(s, e) == Some(code)).map(|(s, e)| (s as u16, e))
}

impl Input {
    fn handle(&mut self, kind: u8, a: u16, b: u16) {
        let pressed = b != 0;
        match kind {
            MOTION => mouse(a as i32, b as i32, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE),
            BUTTON => {
                let changed = if pressed { self.buttons.insert(a) } else { self.buttons.remove(&a) };
                let (down, up, data) = match a {
                    0x110 => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
                    0x111 => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
                    0x112 => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
                    // XBUTTON1 and XBUTTON2
                    0x113 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 1),
                    0x114 => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 2),
                    _ => return,
                };
                if changed {
                    mouse(0, 0, data, if pressed { down } else { up });
                }
            }
            SCROLL => {
                let value = b as i16 as i32;
                // The viewer sends down as positive, like Linux; Windows wants up as positive.
                let (flag, data) = if a == 0 { (MOUSEEVENTF_WHEEL, -value) } else { (MOUSEEVENTF_HWHEEL, value) };
                mouse(0, 0, data, flag);
            }
            KEY => {
                let changed = if pressed { self.keys.insert(a) } else { self.keys.remove(&a) };
                if let (true, Some((scan, extended))) = (changed, scancode(a)) {
                    let mut flags = KEYEVENTF_SCANCODE;
                    if extended {
                        flags |= KEYEVENTF_EXTENDEDKEY;
                    }
                    if !pressed {
                        flags |= KEYEVENTF_KEYUP;
                    }
                    send_input(INPUT {
                        r#type: INPUT_KEYBOARD,
                        Anonymous: INPUT_0 {
                            ki: KEYBDINPUT { wVk: 0, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 },
                        },
                    });
                }
            }
            RELEASE => {
                for key in self.keys.clone() {
                    self.handle(KEY, key, 0);
                }
                for button in self.buttons.clone() {
                    self.handle(BUTTON, button, 0);
                }
            }
            _ => {}
        }
    }
}

fn encoder() -> Res<Encoder> {
    // shortcut: fixed bitrate, adapt it if used over a slow link
    let config = EncoderConfig::new()
        // Measured on 1080p scrolling: 41 ms per frame, against 103 ms with the screen content mode.
        .usage_type(UsageType::CameraVideoRealTime)
        .complexity(Complexity::Low)
        .rate_control_mode(RateControlMode::Bitrate)
        .bitrate(BitRate::from_bps(20_000_000))
        .max_frame_rate(FrameRate::from_hz(FPS as f32))
        .skip_frames(false)
        .num_threads(4);
    Ok(Encoder::with_api_config(OpenH264API::from_source(), config)?)
}

/// The keyboard layout is the one of this PC: Windows applies it to the scancodes.
pub fn run(_layout: &str) -> Res<()> {
    if refuse_file().exists() {
        return Err("remote control is turned off on this PC".into());
    }
    let mut screen = Screen::open()?;
    let input = Arc::new(Mutex::new(Input { keys: HashSet::new(), buttons: HashSet::new() }));
    let shared = input;
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut m = [0; 5];
        while stdin.read_exact(&mut m).is_ok() && !refuse_file().exists() {
            let (a, b) = (u16::from_le_bytes([m[1], m[2]]), u16::from_le_bytes([m[3], m[4]]));
            shared.lock().unwrap().handle(m[0], a, b);
        }
        // Keep the lock: nothing may be pressed again after the release.
        let mut input = shared.lock().unwrap();
        input.handle(RELEASE, 0, 0);
        std::process::exit(0)
    });

    let (w, h) = (screen.w & !1, screen.h & !1);
    let mut encoder = encoder()?;
    let mut flv = Flv::new(std::io::stdout().lock())?;
    let mut yuv = YUVBuffer::new(w, h);
    let mut bgra = Vec::with_capacity(w * h * 4);
    let mut first = true;
    loop {
        let started = Instant::now();
        // The first image must come even on a still screen: the viewer waits for it.
        let wait = if first { Duration::ZERO } else { Duration::from_millis(500) };
        let changed = screen.next(&mut bgra, wait)?;
        if changed || first && !bgra.is_empty() {
            first = false;
            yuv.read_bgra8(BgraSliceU8::new(&bgra, (w, h)));
            let stream = encoder.encode(&yuv)?;
            let mut nals = Vec::new();
            for l in 0..stream.num_layers() {
                let layer = stream.layer(l).unwrap();
                for n in 0..layer.nal_count() {
                    nals.push(strip_start_code(layer.nal_unit(n).unwrap()).to_vec());
                }
            }
            flv.frame(&nals.iter().map(Vec::as_slice).collect::<Vec<_>>())?;
        }
        std::thread::sleep((Duration::from_secs(1) / FPS).saturating_sub(started.elapsed()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scancodes_go_back() {
        for code in [16, 30, 42, 54, 97, 100, 103, 105, 111, 125] {
            let (scan, extended) = scancode(code).unwrap();
            assert_eq!(evdev(scan as u32, extended), Some(code));
        }
        assert_eq!(scancode(0x110), None);
    }

    /// Run by hand: cargo test --release speed -- --ignored --nocapture
    #[test]
    #[ignore]
    fn speed() {
        let (w, h) = (1920, 1080);
        let mut encoder = encoder().unwrap();
        let mut yuv = YUVBuffer::new(w, h);
        let (mut convert, mut encode) = (Duration::ZERO, Duration::ZERO);
        for n in 0..60usize {
            // Text-like blocks that scroll.
            let bgra: Vec<u8> = (0..w * h * 4)
                .map(|i| {
                    let (x, y) = (i / 4 % w / 3, (i / 4 / w + n * 8) / 5);
                    if (x * 31 ^ y * 17) % 7 < 2 { 230 } else { 25 }
                })
                .collect();
            let start = Instant::now();
            yuv.read_bgra8(BgraSliceU8::new(&bgra, (w, h)));
            convert += start.elapsed();
            let start = Instant::now();
            let _ = encoder.encode(&yuv).unwrap().to_vec();
            encode += start.elapsed();
        }
        println!("per frame: convert {:?}, encode {:?}", convert / 60, encode / 60);
    }

    #[test]
    fn flv_frames() {
        assert_eq!(strip_start_code(&[0, 0, 0, 1, 0x65, 9]), [0x65, 9]);
        assert_eq!(strip_start_code(&[0, 0, 1, 0x41]), [0x41]);
        let mut out = Vec::new();
        let mut flv = Flv::new(&mut out).unwrap();
        let (sps, pps, idr): (&[u8], &[u8], &[u8]) = (&[0x67, 66, 0, 30], &[0x68, 1], &[0x65, 5]);
        flv.frame(&[sps, pps, idr]).unwrap();
        flv.frame(&[&[0x41, 7]]).unwrap();
        // header, sets tag, key frame tag, frame tag: the viewer's reader must take all of them
        let mut rest = &out[13..];
        let tags: Vec<Vec<u8>> = (0..3).map(|_| crate::client::read_tag(&mut rest).unwrap()).collect();
        assert!(rest.is_empty());
        assert_eq!(tags[0], [0, 0, 0, 1, 0x67, 66, 0, 30, 0, 0, 0, 1, 0x68, 1]);
        assert_eq!(tags[1], [0, 0, 0, 1, 0x65, 5]);
        assert_eq!(tags[2], [0, 0, 0, 1, 0x41, 7]);
    }
}
