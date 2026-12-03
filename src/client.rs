//! The viewer window, on both systems. The video arrives as H.264 in FLV; Windows decodes it
//! with openh264, Linux with ffmpeg (which the Linux side already needs to be controlled).

use crate::net::{self, Incoming};
use crate::{BUTTON, KEY, MOTION, RELEASE, SCROLL};
use glow::HasContext;
use glutin::config::ConfigTemplateBuilder;
use glutin::context::{ContextAttributesBuilder, PossiblyCurrentContext};
use glutin::display::GetGlDisplay;
use glutin::prelude::*;
use glutin::surface::{Surface, SwapInterval, WindowSurface};
use glutin_winit::{DisplayBuilder, GlWindow};
use std::error::Error;
use std::io::{self, Read, Write};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::raw_window_handle::HasWindowHandle;
use winit::window::{Fullscreen, Window, WindowId};

static INPUT: OnceLock<Sender<[u8; 5]>> = OnceLock::new();
static FOCUSED: AtomicBool = AtomicBool::new(false);

fn send(kind: u8, a: u16, b: u16) {
    let ([a0, a1], [b0, b1]) = (a.to_le_bytes(), b.to_le_bytes());
    if let Some(tx) = INPUT.get() {
        let _ = tx.send([kind, a0, a1, b0, b1]);
    }
}

/// Windows scancode to Linux evdev code.
#[cfg(windows)]
pub fn evdev(scan: u32, extended: bool) -> Option<u16> {
    Some(match (extended, scan) {
        (false, 0x45) => 119, // Pause
        (true, 0x45) => 69,   // Num Lock
        (false, 1..=0x58) => scan as u16,
        (true, 0x36) => 54, // right Shift
        (true, 0x1C) => 96,
        (true, 0x1D) => 97,
        (true, 0x35) => 98,
        (true, 0x37) => 99,
        (true, 0x38) => 100,
        (true, 0x47..=0x49) => (scan - 0x47 + 102) as u16,
        (true, 0x4B) => 105,
        (true, 0x4D) => 106,
        (true, 0x4F..=0x53) => (scan - 0x4F + 107) as u16,
        (true, 0x5B..=0x5D) => (scan - 0x5B + 125) as u16,
        (true, 0x20) => 113,
        (true, 0x2E) => 114,
        (true, 0x30) => 115,
        (true, 0x10) => 165,
        (true, 0x19) => 163,
        (true, 0x22) => 164,
        _ => return None,
    })
}

#[cfg(windows)]
mod keyboard {
    use super::{FOCUSED, KEY, evdev, send};
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::sync::atomic::Ordering;
    use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_UP, MSG,
        SetWindowsHookExW, WH_KEYBOARD_LL,
    };

    thread_local! {
        static SWALLOWED: RefCell<HashSet<u16>> = RefCell::default();
    }

    /// A hook, because the Windows key and Alt+Tab never reach a normal window.
    unsafe extern "system" fn on_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        const F11: u16 = 87;
        if code == HC_ACTION as i32 {
            let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
            let down = info.flags & LLKHF_UP == 0;
            if let Some(key) = evdev(info.scanCode, info.flags & LLKHF_EXTENDED != 0)
                && key != F11
            {
                // Only take the release of a key whose press we took, or Windows keeps it stuck.
                let ours = SWALLOWED.with_borrow_mut(|keys| {
                    if down {
                        let focused = FOCUSED.load(Ordering::Relaxed);
                        if focused {
                            keys.insert(key);
                        }
                        focused
                    } else {
                        keys.remove(&key)
                    }
                });
                if ours {
                    send(KEY, key, down as u16);
                    return 1;
                }
            }
        }
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
    }

    pub fn start() {
        std::thread::spawn(|| unsafe {
            let module = GetModuleHandleW(std::ptr::null());
            if SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), module, 0).is_null() {
                eprintln!("keyboard not captured: {}", std::io::Error::last_os_error());
            }
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {}
        });
    }
}

/// Reads one FLV tag and returns its H.264 as Annex B (empty when the tag holds none).
#[cfg(windows)]
pub(crate) fn read_tag(stream: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut head = [0; 11];
    stream.read_exact(&mut head)?;
    let size = u32::from_be_bytes([0, head[1], head[2], head[3]]) as usize;
    let mut data = vec![0; size + 4]; // + trailing tag size
    stream.read_exact(&mut data)?;
    data.truncate(size);
    let mut out = Vec::with_capacity(size + 64);
    if head[0] == 9 && size > 5 && data[0] & 15 == 7 {
        let mut body = &data[5..];
        let complete = match data[1] {
            0 => parameter_sets(body, &mut out),
            1 => {
                while !body.is_empty() && push_nal(&mut body, 4, &mut out).is_some() {}
                body.is_empty().then_some(())
            }
            _ => Some(()),
        };
        complete.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "truncated FLV tag"))?;
    }
    Ok(out)
}

#[cfg(windows)]
fn parameter_sets(body: &[u8], out: &mut Vec<u8>) -> Option<()> {
    let mut rest = body.get(5..)?;
    for mask in [31, 255] {
        let (count, tail) = rest.split_first()?;
        rest = tail;
        for _ in 0..count & mask {
            push_nal(&mut rest, 2, out)?;
        }
    }
    Some(())
}

#[cfg(windows)]
fn push_nal(rest: &mut &[u8], prefix: usize, out: &mut Vec<u8>) -> Option<()> {
    let (len, tail) = rest.split_at_checked(prefix)?;
    let len = len.iter().fold(0, |n, b| n << 8 | *b as usize);
    let (nal, tail) = tail.split_at_checked(len)?;
    out.extend([0, 0, 0, 1]);
    out.extend(nal);
    *rest = tail;
    Some(())
}

#[derive(Default)]
struct Frame {
    rgba: Vec<u8>,
    w: usize,
    h: usize,
    new: bool,
}

/// Puts a decoded image in `frame` and asks the window to draw it.
fn show(frame: &Mutex<Frame>, window: &Window, w: usize, h: usize, fill: impl FnOnce(&mut Vec<u8>)) {
    let mut f = frame.lock().unwrap();
    f.rgba.resize(w * h * 4, 0);
    fill(&mut f.rgba);
    (f.w, f.h, f.new) = (w, h, true);
    drop(f);
    window.request_redraw();
}

#[cfg(windows)]
fn decode(mut stream: Incoming, frame: &Mutex<Frame>, window: &Window) -> Result<(), Box<dyn Error>> {
    use openh264::{decoder::Decoder, formats::YUVSource};
    let mut decoder = Decoder::new()?;
    stream.read_exact(&mut [0; 13])?; // FLV header
    loop {
        let h264 = read_tag(&mut stream)?;
        if h264.is_empty() {
            continue;
        }
        if let Some(yuv) = decoder.decode(&h264)? {
            let (w, h) = yuv.dimensions();
            show(frame, window, w, h, |rgba| yuv.write_rgba8(rgba));
        }
    }
}

#[cfg(unix)]
fn decode(mut stream: Incoming, frame: &Mutex<Frame>, window: &Window) -> Result<(), Box<dyn Error>> {
    use std::process::{Command, Stdio};
    // One thread: every frame comes out as soon as it went in. No "nobuffer": it drops the first
    // frame, and nothing decodes without it. "passthrough": else ffmpeg invents frames.
    let args = "-loglevel error -probesize 32 -analyzeduration 0 -flags low_delay -threads 1 -f flv -i - \
        -fps_mode passthrough -f image2pipe -c:v pam -pix_fmt rgba -flush_packets 1 -";
    let mut ffmpeg = Command::new("ffmpeg")
        .args(args.split_whitespace())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ffmpeg is needed to see the other PC: {e}"))?;
    let mut input = ffmpeg.stdin.take().unwrap();
    let feed = std::thread::spawn(move || io::copy(&mut stream, &mut input));
    let mut pictures = io::BufReader::new(ffmpeg.stdout.take().unwrap());
    let mut next = Vec::new();
    while let Some((w, h)) = pam_header(&mut pictures)? {
        // Read before taking the lock, which the mouse events need too.
        next.resize(w * h * 4, 0);
        pictures.read_exact(&mut next)?;
        show(frame, window, w, h, |rgba| std::mem::swap(rgba, &mut next));
    }
    // ffmpeg stopped: the reason is on the link.
    feed.join().unwrap()?;
    Err("the video stopped".into())
}

/// Reads "P7 ... ENDHDR\n" and returns the size, or None at the end of the stream.
#[cfg(unix)]
fn pam_header(reader: &mut impl io::BufRead) -> io::Result<Option<(usize, usize)>> {
    let (mut w, mut h) = (0, 0);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let mut words = line.split_whitespace();
        match (words.next(), words.next().and_then(|n| n.parse().ok())) {
            (Some("WIDTH"), Some(n)) => w = n,
            (Some("HEIGHT"), Some(n)) => h = n,
            (Some("ENDHDR"), _) if w > 0 && h > 0 => return Ok(Some((w, h))),
            (Some("ENDHDR"), _) => return Err(io::Error::other("image without a size")),
            _ => {}
        }
    }
}

/// Where the image sits in the window, ratio kept: x, y, width, height.
fn fit(win: PhysicalSize<u32>, w: usize, h: usize) -> (i32, i32, i32, i32) {
    let (ww, wh) = (win.width as f64, win.height as f64);
    let scale = (ww / w as f64).min(wh / h as f64);
    let (dw, dh) = (w as f64 * scale, h as f64 * scale);
    (((ww - dw) / 2.0) as i32, ((wh - dh) / 2.0) as i32, dw.round() as i32, dh.round() as i32)
}

struct Gl {
    gl: glow::Context,
    surface: Surface<WindowSurface>,
    context: PossiblyCurrentContext,
}

fn init_gl(
    event_loop: &ActiveEventLoop,
    attributes: winit::window::WindowAttributes,
) -> Result<(Window, Gl), Box<dyn Error>> {
    let (window, config) = DisplayBuilder::new()
        .with_window_attributes(Some(attributes))
        .build(event_loop, ConfigTemplateBuilder::new(), |mut configs| configs.next().unwrap())?;
    let window = window.ok_or("no window")?;
    let display = config.display();
    let attributes = ContextAttributesBuilder::new().build(Some(window.window_handle()?.as_raw()));
    let context = unsafe { display.create_context(&config, &attributes)? };
    let surface_attributes = window.build_surface_attributes(<_>::default())?;
    let surface = unsafe { display.create_window_surface(&config, &surface_attributes)? };
    let context = context.make_current(&surface)?;
    // No vsync: it would hold back mouse events, handled on this thread too.
    let _ = surface.set_swap_interval(&context, SwapInterval::DontWait);
    let gl = unsafe { glow::Context::from_loader_function_cstr(|s| display.get_proc_address(s)) };
    unsafe {
        let head = if gl.version().is_embedded { "#version 100\nprecision mediump float;\n" } else { "#version 110\n" };
        let program = gl.create_program()?;
        for (kind, body) in [
            (
                glow::VERTEX_SHADER,
                "attribute vec2 p; varying vec2 uv;
                 void main() { uv = vec2(p.x, 1.0 - p.y); gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0); }",
            ),
            (
                glow::FRAGMENT_SHADER,
                "uniform sampler2D t; varying vec2 uv; void main() { gl_FragColor = texture2D(t, uv); }",
            ),
        ] {
            let shader = gl.create_shader(kind)?;
            gl.shader_source(shader, &format!("{head}{body}"));
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                return Err(gl.get_shader_info_log(shader).into());
            }
            gl.attach_shader(program, shader);
        }
        gl.bind_attrib_location(program, 0, "p");
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(gl.get_program_info_log(program).into());
        }
        gl.use_program(Some(program));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(gl.create_buffer()?));
        let corners: [f32; 8] = [0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0];
        let bytes: Vec<u8> = corners.iter().flat_map(|f| f.to_ne_bytes()).collect();
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &bytes, glow::STATIC_DRAW);
        gl.enable_vertex_attrib_array(0);
        gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, 0, 0);
        gl.bind_texture(glow::TEXTURE_2D, Some(gl.create_texture()?));
        for (name, value) in [
            (glow::TEXTURE_MIN_FILTER, glow::LINEAR),
            (glow::TEXTURE_MAG_FILTER, glow::LINEAR),
            (glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE),
            (glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE),
        ] {
            gl.tex_parameter_i32(glow::TEXTURE_2D, name, value as i32);
        }
        gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
    }
    Ok((window, Gl { gl, surface, context }))
}

fn paint(gl: &Gl, win: PhysicalSize<u32>, frame: &mut Frame) {
    let (x, y, w, h) = fit(win, frame.w, frame.h);
    let g = &gl.gl;
    unsafe {
        g.viewport(0, 0, win.width as i32, win.height as i32);
        g.clear_color(0.0, 0.0, 0.0, 1.0);
        g.clear(glow::COLOR_BUFFER_BIT);
        if frame.new {
            g.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA as i32,
                frame.w as i32,
                frame.h as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(&frame.rgba)),
            );
            frame.new = false;
        }
        g.viewport(x, win.height as i32 - y - h, w, h);
        g.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
    }
    let _ = gl.surface.swap_buffers(&gl.context);
}

struct App {
    video: Option<Incoming>,
    window: Option<Arc<Window>>,
    gl: Option<Gl>,
    frame: Arc<Mutex<Frame>>,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let Some(video) = self.video.take() else { return };
        let mut attributes = Window::default_attributes()
            .with_title("Ruby Remote (F11: full screen)")
            .with_inner_size(PhysicalSize::new(1280, 800));
        #[cfg(windows)]
        {
            use winit::platform::windows::IconExtWindows;
            attributes = attributes.with_window_icon(winit::window::Icon::from_resource(1, None).ok());
        }
        #[cfg(unix)]
        {
            use winit::platform::wayland::WindowAttributesExtWayland;
            attributes = attributes.with_name("ruby-remote", "");
        }
        let (window, gl) = match init_gl(event_loop, attributes) {
            Ok(done) => done,
            Err(e) => {
                eprintln!("cannot open the display: {e}");
                std::process::exit(1);
            }
        };
        let window = Arc::new(window);
        self.gl = Some(gl);
        self.window = Some(window.clone());
        let frame = self.frame.clone();
        std::thread::spawn(move || {
            // A cut stream says nothing useful.
            if let Err(e) = decode(video, &frame, &window)
                && e.downcast_ref::<io::Error>().is_none_or(|e| e.kind() != io::ErrorKind::UnexpectedEof)
            {
                eprintln!("connection ended: {e}");
            }
            std::process::exit(1);
        });
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let (Some(window), Some(gl)) = (&self.window, &self.gl) else { return };
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Focused(focused) => {
                FOCUSED.store(focused, Ordering::Relaxed);
                if !focused {
                    send(RELEASE, 0, 0);
                }
            }
            WindowEvent::Resized(size) => {
                if let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height)) {
                    gl.surface.resize(&gl.context, w, h);
                }
                window.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                let mut frame = self.frame.lock().unwrap();
                if frame.w > 0 {
                    paint(gl, window.inner_size(), &mut frame);
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if event.physical_key == PhysicalKey::Code(KeyCode::F11) {
                    if event.state == ElementState::Pressed && !event.repeat {
                        let full = window.fullscreen().is_none();
                        window.set_fullscreen(full.then_some(Fullscreen::Borderless(None)));
                    }
                    return;
                }
                // On Windows the hook already sent it.
                #[cfg(unix)]
                if !event.repeat
                    && let Some(code) =
                        winit::platform::scancode::PhysicalKeyExtScancode::to_scancode(event.physical_key)
                {
                    send(KEY, code as u16, event.state.is_pressed() as u16);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let frame = self.frame.lock().unwrap();
                if frame.w > 0 {
                    let (x, y, w, h) = fit(window.inner_size(), frame.w, frame.h);
                    // The cast saturates, so the black bars map to the screen edge.
                    let map = |p: f64, start: i32, len: i32| ((p - start as f64) / len as f64 * 65535.0) as u16;
                    send(MOTION, map(position.x, x, w), map(position.y, y, h));
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let code = match button {
                    MouseButton::Left => 0x110,
                    MouseButton::Right => 0x111,
                    MouseButton::Middle => 0x112,
                    MouseButton::Back => 0x113,
                    MouseButton::Forward => 0x114,
                    MouseButton::Other(_) => return,
                };
                send(BUTTON, code, state.is_pressed() as u16);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                // shortcut: touchpad pixels become rough notches; send fine values if scrolling feels jumpy
                let (x, y) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (x, y),
                    MouseScrollDelta::PixelDelta(p) => (p.x as f32 / 40.0, p.y as f32 / 40.0),
                };
                for (axis, lines) in [(0, -y), (1, x)] {
                    if lines != 0.0 {
                        send(SCROLL, axis, (lines * 120.0) as i16 as u16);
                    }
                }
            }
            _ => {}
        }
    }
}

pub fn run(number: &str, layout: &str) -> Result<(), Box<dyn Error>> {
    let number = net::parse_number(number).ok_or("invalid number")?;
    let mut password = String::new();
    io::stdin().read_to_string(&mut password)?;
    let (video, mut input) = net::connect(number, layout, &password).map_err(|e| e.to_string())?;
    let (tx, rx) = channel::<[u8; 5]>();
    INPUT.set(tx).unwrap();
    std::thread::spawn(move || {
        for message in rx {
            if input.write_all(&message).is_err() {
                break;
            }
        }
    });
    #[cfg(windows)]
    keyboard::start();
    let mut app = App { video: Some(video), window: None, gl: None, frame: Arc::default() };
    let event_loop = EventLoop::new()?;
    // Windows skips our keyboard hook while winit listens to raw input.
    #[cfg(windows)]
    event_loop.listen_device_events(winit::event_loop::DeviceEvents::Never);
    event_loop.run_app(&mut app)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn scancodes() {
        assert_eq!(evdev(0x10, false), Some(16)); // A on AZERTY
        assert_eq!(evdev(0x5B, true), Some(125)); // Super
        assert_eq!(evdev(0x48, true), Some(103)); // Up
        assert_eq!(evdev(0x53, true), Some(111)); // Delete
        assert_eq!(evdev(0x21D, false), None); // fake Ctrl Windows adds to AltGr
    }

    #[cfg(windows)]
    #[test]
    fn flv_tags() {
        let tag = |body: &[u8]| {
            let mut t = vec![9, 0, 0, body.len() as u8, 0, 0, 0, 0, 0, 0, 0];
            t.extend(body);
            t.extend([0; 4]);
            read_tag(&mut &t[..])
        };
        let sets = [0x17, 0, 0, 0, 0, 1, 66, 0, 30, 255, 0xE1, 0, 2, 7, 8, 1, 0, 1, 9];
        assert_eq!(tag(&sets).unwrap(), [0, 0, 0, 1, 7, 8, 0, 0, 0, 1, 9]);
        assert_eq!(tag(&[0x27, 1, 0, 0, 0, 0, 0, 0, 1, 5]).unwrap(), [0, 0, 0, 1, 5]);
        assert!(tag(&[0x27, 1, 0, 0, 0, 0, 0, 0, 9, 5]).is_err());
    }

    #[test]
    fn letterbox() {
        assert_eq!(fit(PhysicalSize::new(1440, 1080), 1440, 900), (0, 90, 1440, 900));
    }

    #[cfg(unix)]
    #[test]
    fn pam() {
        let mut data = &b"P7\nWIDTH 4\nHEIGHT 2\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\nxx"[..];
        assert_eq!(pam_header(&mut data).unwrap(), Some((4, 2)));
        assert_eq!(data, b"xx");
        assert_eq!(pam_header(&mut &b""[..]).unwrap(), None);
    }
}
