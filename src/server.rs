use crate::net::refuse_file;
use crate::{BUTTON, KEY, MOTION, RELEASE, SCROLL};
use rustix::fs::{MemfdFlags, ftruncate, memfd_create};
use std::collections::HashSet;
use std::convert::Infallible;
use std::error::Error;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_output::WlOutput, wl_pointer, wl_registry, wl_registry::WlRegistry,
    wl_seat::WlSeat, wl_shm, wl_shm_pool::WlShmPool,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

const FPS: u32 = 60;

type Res<T> = Result<T, Box<dyn Error>>;
/// Pixel format, width, height, stride.
type Layout = (wl_shm::Format, u32, u32, u32);

#[derive(Default)]
struct State {
    layout: Option<Layout>,
    /// Some(true) = frame copied, Some(false) = the compositor refused.
    done: Option<bool>,
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_screencopy_frame_v1::Event;
        match event {
            Event::Buffer { format: WEnum::Value(f), width, height, stride } => {
                state.layout = Some((f, width, height, stride))
            }
            Event::Ready { .. } => state.done = Some(true),
            Event::Failed => state.done = Some(false),
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore WlOutput);
delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: WlShmPool);
delegate_noop!(State: ZwlrScreencopyManagerV1);
delegate_noop!(State: ZwlrVirtualPointerManagerV1);
delegate_noop!(State: ZwlrVirtualPointerV1);
delegate_noop!(State: ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ZwpVirtualKeyboardV1);

/// SSH sessions have no WAYLAND_DISPLAY, so take the first socket that answers.
fn connect() -> Res<Connection> {
    let dir = format!("/run/user/{}", rustix::process::getuid().as_raw());
    for entry in std::fs::read_dir(&dir)?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("wayland-")
            && !name.ends_with(".lock")
            && let Ok(socket) = UnixStream::connect(entry.path())
        {
            return Ok(Connection::from_socket(socket)?);
        }
    }
    Err(format!("no Wayland session in {dir}").into())
}

fn encoder((format, w, h, stride): Layout) -> Res<Child> {
    let pixels = match format {
        wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888 => "bgr0",
        wl_shm::Format::Xbgr8888 | wl_shm::Format::Abgr8888 => "rgb0",
        other => return Err(format!("unsupported screen format: {other:?}").into()),
    };
    if stride != w * 4 {
        return Err(format!("unexpected stride: {stride} for {w} px").into());
    }
    // shortcut: fixed quality and bitrate cap, adapt them if used over a slow link
    let args = format!(
        "-loglevel error -fflags nobuffer -probesize 32 -analyzeduration 0 \
         -f rawvideo -pixel_format {pixels} -video_size {w}x{h} -framerate {FPS} -i - \
         -vf crop=trunc(iw/2)*2:trunc(ih/2)*2 -pix_fmt yuv420p \
         -c:v libx264 -preset ultrafast -tune zerolatency -crf 22 -maxrate 25M -bufsize 2M -g 600 \
         -f flv -flvflags no_duration_filesize -flush_packets 1 -"
    );
    Ok(Command::new("ffmpeg").args(args.split_whitespace()).stdin(Stdio::piped()).spawn()?)
}

pub fn run(layout: &str) -> Res<()> {
    if refuse_file().exists() {
        return Err("remote control is turned off on this PC".into());
    }
    let conn = connect()?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();
    let seat: WlSeat = globals.bind(&qh, 1..=1, ())?;
    // shortcut: first monitor only, add a choice when the PC gets a second screen
    let output: WlOutput = globals.bind(&qh, 1..=1, ())?;
    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let screencopy: ZwlrScreencopyManagerV1 = globals.bind(&qh, 2..=2, ())?;
    let pointers: ZwlrVirtualPointerManagerV1 = globals.bind(&qh, 2..=2, ())?;
    let keyboards: ZwpVirtualKeyboardManagerV1 = globals.bind(&qh, 1..=1, ())?;

    let keyboard = keyboards.create_virtual_keyboard(&seat, &qh, ());
    let keymap = Command::new("xkbcli").args(["compile-keymap", "--layout", layout]).output()?;
    if !keymap.status.success() {
        return Err(format!("unknown keyboard layout: {layout}").into());
    }
    let mut text = keymap.stdout;
    text.push(0);
    let mut file = File::from(memfd_create("keymap", MemfdFlags::CLOEXEC)?);
    file.write_all(&text)?;
    keyboard.keymap(1, file.as_fd(), text.len() as u32);

    let input = Input {
        pointer: pointers.create_virtual_pointer_with_output(Some(&seat), Some(&output), &qh, ()),
        keyboard,
        start: Instant::now(),
        keys: HashSet::new(),
        buttons: HashSet::new(),
        locked: NUM_LOCK,
        alt_gr: if layout == "us" { 8 } else { 128 },
    };
    input.modifiers();
    queue.roundtrip(&mut State::default())?;


    let input = Arc::new(Mutex::new(input));
    let stop = {
        let (input, conn) = (input.clone(), conn.clone());
        move || -> ! {
            // Keep the lock until the end: nothing may be pressed again after the release.
            let mut input = input.lock().unwrap();
            input.handle(RELEASE, 0, 0);
            let _ = conn.flush();
            std::process::exit(0)
        }
    };
    let watch_stop = stop.clone();
    std::thread::spawn(move || {
        while !refuse_file().exists() {
            std::thread::sleep(Duration::from_millis(200));
        }
        eprintln!("remote control was turned off on the other PC");
        watch_stop()
    });
    let (input_stop, input_conn) = (stop.clone(), conn.clone());
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut m = [0; 5];
        while stdin.read_exact(&mut m).is_ok() {
            let (a, b) = (u16::from_le_bytes([m[1], m[2]]), u16::from_le_bytes([m[3], m[4]]));
            input.lock().unwrap().handle(m[0], a, b);
            let _ = input_conn.flush();
        }
        input_stop()
    });
    let Err(e) = capture(&mut queue, &qh, &screencopy, &output, &shm);
    eprintln!("{e}");
    stop()
}

fn capture(
    queue: &mut EventQueue<State>,
    qh: &QueueHandle<State>,
    screencopy: &ZwlrScreencopyManagerV1,
    output: &WlOutput,
    shm: &wl_shm::WlShm,
) -> Res<Infallible> {
    let mut state = State::default();
    let mut last = Vec::new();
    let mut target: Option<(Layout, WlBuffer, memmap2::Mmap, Child)> = None;
    loop {
        let started = Instant::now();
        state.layout = None;
        state.done = None;
        // No cursor in the image: the viewer shows its own, without the network delay.
        let frame = screencopy.capture_output(0, output, qh, ());
        while state.layout.is_none() && state.done.is_none() {
            queue.blocking_dispatch(&mut state)?;
        }
        if let Some(layout) = state.layout {
            if target.as_ref().is_some_and(|t| t.0 != layout) {
                return Err("the screen resolution changed, connect again".into());
            }
            let first = target.is_none();
            if first {
                let (format, w, h, stride) = layout;
                let size = stride * h;
                let fd = memfd_create("frame", MemfdFlags::CLOEXEC)?;
                ftruncate(&fd, size as u64)?;
                let pool = shm.create_pool(fd.as_fd(), size as i32, qh, ());
                let buffer =
                    pool.create_buffer(0, w as i32, h as i32, stride as i32, format, qh, ());
                let map = unsafe { memmap2::Mmap::map(&fd)? };
                target = Some((layout, buffer, map, encoder(layout)?));
            }
            let (_, buffer, map, ffmpeg) = target.as_mut().unwrap();
            // Waits for the screen to change, so a still screen costs nothing to encode.
            if first {
                frame.copy(buffer);
            } else {
                frame.copy_with_damage(buffer);
            }
            while state.done.is_none() {
                queue.blocking_dispatch(&mut state)?;
            }
            // Hyprland often reports damage where no pixel changed.
            if state.done == Some(true) && last != map[..] {
                last.clear();
                last.extend_from_slice(map);
                ffmpeg.stdin.as_mut().unwrap().write_all(&last)?;
            }
        }
        frame.destroy();
        if state.done == Some(false) {
            // Screen off: keep trying without spinning.
            std::thread::sleep(Duration::from_millis(200));
        }
        std::thread::sleep((Duration::from_secs(1) / FPS).saturating_sub(started.elapsed()));
    }
}

const CAPS_LOCK: u32 = 2;
const NUM_LOCK: u32 = 16;

struct Input {
    pointer: ZwlrVirtualPointerV1,
    keyboard: ZwpVirtualKeyboardV1,
    start: Instant,
    keys: HashSet<u32>,
    buttons: HashSet<u32>,
    locked: u32,
    alt_gr: u32,
}

impl Input {
    fn handle(&mut self, kind: u8, a: u16, b: u16) {
        let time = self.start.elapsed().as_millis() as u32;
        let code = a as u32;
        match kind {
            MOTION => {
                self.pointer.motion_absolute(time, code, b as u32, 65535, 65535);
                self.pointer.frame();
            }
            BUTTON => {
                let (changed, state) = if b != 0 {
                    (self.buttons.insert(code), wl_pointer::ButtonState::Pressed)
                } else {
                    (self.buttons.remove(&code), wl_pointer::ButtonState::Released)
                };
                if changed {
                    self.pointer.button(time, code, state);
                    self.pointer.frame();
                }
            }
            SCROLL => {
                let axis = if a == 0 {
                    wl_pointer::Axis::VerticalScroll
                } else {
                    wl_pointer::Axis::HorizontalScroll
                };
                let value = b as i16 as i32;
                self.pointer.axis_source(wl_pointer::AxisSource::Wheel);
                self.pointer.axis_discrete(time, axis, value as f64 / 8.0, value / 120);
                self.pointer.frame();
            }
            KEY => {
                // Windows auto-repeats held keys; Wayland clients repeat by themselves.
                let changed = if b != 0 { self.keys.insert(code) } else { self.keys.remove(&code) };
                if changed {
                    if b != 0 {
                        self.locked ^= match code {
                            58 => CAPS_LOCK,
                            69 => NUM_LOCK,
                            _ => 0,
                        };
                    }
                    self.keyboard.key(time, code, (b != 0) as u32);
                    self.modifiers();
                }
            }
            RELEASE => {
                for key in self.keys.clone() {
                    self.handle(KEY, key as u16, 0);
                }
                for button in self.buttons.clone() {
                    self.handle(BUTTON, button as u16, 0);
                }
            }
            _ => {}
        }
    }

    fn modifiers(&self) {
        let held = self.keys.iter().fold(0, |mods, key| {
            mods | match key {
                42 | 54 => 1,
                29 | 97 => 4,
                56 => 8,
                125 | 126 => 64,
                100 => self.alt_gr,
                _ => 0,
            }
        });
        self.keyboard.modifiers(held, 0, self.locked, 0);
    }
}
