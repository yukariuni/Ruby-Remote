//! Local network: device numbers, finding a PC by its number, the encrypted link, who may enter.
//!
//! A number is a slow hash of the device's public key. The viewer checks it during the handshake,
//! so another PC cannot answer in its place without years of computing.

use argon2::Argon2;
use snow::{Builder, HandshakeState, Keypair, StatelessTransportState};
use std::error::Error;
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Res<T> = Result<T, Box<dyn Error + Send + Sync>>;

const PORT: u16 = 47815;
const NOISE: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
const PROLOGUE: &[u8] = b"ruby-remote 1";
const ASK: &[u8] = b"ruby-remote?";
const HERE: &[u8] = b"ruby-remote!";
/// Largest plain text in one Noise message, kind byte included.
const CHUNK: usize = 65535 - 16;
const BEAT_EVERY: Duration = Duration::from_secs(2);
const SILENCE: Duration = Duration::from_secs(10);
const ANSWER_TIME: Duration = Duration::from_secs(60);
pub const MIN_PASSWORD: usize = 8;

/// Keyboard layouts offered by the panel, and the only ones a host accepts.
pub const LAYOUTS: [(&str, &str); 7] = [
    ("fr", "French (AZERTY)"),
    ("us", "US (QWERTY)"),
    ("be", "Belgian"),
    ("ch", "Swiss"),
    ("gb", "British"),
    ("de", "German"),
    ("es", "Spanish"),
];

// --- This device ---

pub fn config_dir() -> PathBuf {
    let (var, name) = if cfg!(windows) { ("APPDATA", "RubyRemote") } else { ("HOME", ".config/ruby-remote") };
    PathBuf::from(std::env::var_os(var).unwrap_or_default()).join(name)
}

/// Present = nobody may control this PC.
pub fn refuse_file() -> PathBuf {
    config_dir().join("refuse")
}

fn password_file() -> PathBuf {
    config_dir().join("password")
}

fn write_private(path: PathBuf, data: &[u8]) -> io::Result<()> {
    fs::create_dir_all(config_dir())?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(data)
}

/// The key pair of this device, made on the first run. Losing the file means a new number.
fn device_key() -> Res<Keypair> {
    let path = config_dir().join("key");
    match fs::read(&path) {
        Ok(bytes) if bytes.len() == 64 => {
            Ok(Keypair { private: bytes[..32].to_vec(), public: bytes[32..].to_vec() })
        }
        Ok(_) => Err(format!("damaged key file: {}", path.display()).into()),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let key = Builder::new(NOISE.parse()?).generate_keypair()?;
            write_private(path, &[&key.private[..], &key.public[..]].concat())?;
            Ok(key)
        }
        Err(e) => Err(e.into()),
    }
}

fn slow_hash(data: &[u8], salt: &[u8]) -> Res<[u8; 32]> {
    let mut out = [0; 32];
    Argon2::default().hash_password_into(data, salt, &mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

fn number_of(public: &[u8]) -> Res<u64> {
    let hash = slow_hash(public, b"ruby-remote number")?;
    Ok(1_000_000_000 + u64::from_le_bytes(hash[..8].try_into()?) % 9_000_000_000)
}

/// 1234567890 -> "1 234 567 890"
pub fn show_number(n: u64) -> String {
    format!("{} {:03} {:03} {:03}", n / 1_000_000_000, n / 1_000_000 % 1000, n / 1000 % 1000, n % 1000)
}

pub fn parse_number(text: &str) -> Option<u64> {
    let digits: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let valid = digits.len() == 10 && digits.bytes().all(|b| b.is_ascii_digit()) && !digits.starts_with('0');
    valid.then(|| digits.parse().ok()).flatten()
}

pub fn has_password() -> bool {
    password_file().exists()
}

/// An empty password removes it: every connection must then be accepted by hand.
pub fn set_password(password: &str) -> Res<()> {
    if password.is_empty() {
        return match fs::remove_file(password_file()) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    if password.chars().count() < MIN_PASSWORD {
        return Err(format!("The password needs at least {MIN_PASSWORD} characters.").into());
    }
    Ok(write_private(password_file(), &slow_hash(password.as_bytes(), &device_key()?.public)?)?)
}

// --- Encrypted link ---

const DATA: u8 = 0;
/// Why the other side stops.
const END: u8 = 1;
const BEAT: u8 = 2;

fn write_frame(mut stream: &TcpStream, data: &[u8]) -> io::Result<()> {
    let mut frame = Vec::with_capacity(data.len() + 2);
    frame.extend((data.len() as u16).to_be_bytes());
    frame.extend(data);
    stream.write_all(&frame)
}

fn read_frame(mut stream: &TcpStream) -> io::Result<Vec<u8>> {
    let mut len = [0; 2];
    stream.read_exact(&mut len)?;
    let mut data = vec![0; u16::from_be_bytes(len) as usize];
    stream.read_exact(&mut data)?;
    Ok(data)
}

pub struct Link {
    stream: TcpStream,
    noise: StatelessTransportState,
    /// Number of messages sent. The lock also keeps them in order on the wire.
    sent: Mutex<u64>,
}

impl Link {
    fn send(&self, kind: u8, data: &[u8]) -> io::Result<()> {
        let mut plain = vec![kind];
        plain.extend(data);
        let mut cipher = vec![0; plain.len() + 16];
        let mut sent = self.sent.lock().unwrap();
        self.noise.write_message(*sent, &plain, &mut cipher).map_err(io::Error::other)?;
        *sent += 1;
        write_frame(&self.stream, &cipher)
    }

    pub fn close(&self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }

    /// Tells the other side why, then closes.
    fn end(&self, why: &str) {
        let _ = self.send(END, why.as_bytes());
        let _ = self.stream.shutdown(std::net::Shutdown::Write);
    }

    /// Like `end`, when nobody reads this link any more. Closing with unread data (beats) resets the
    /// connection, and the other side could lose the reason: read until it leaves, 2 s at most.
    fn refuse(&self, why: &str) {
        self.end(why);
        let _ = self.stream.set_read_timeout(Some(Duration::from_secs(1)));
        let until = Instant::now() + Duration::from_secs(1);
        while Instant::now() < until && matches!((&self.stream).read(&mut [0; 4096]), Ok(1..)) {}
    }
}

pub struct Incoming {
    link: Arc<Link>,
    received: u64,
    rest: Vec<u8>,
}

impl Read for Incoming {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.rest.is_empty() {
            let cipher = match read_frame(&self.link.stream) {
                Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(0),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    return Err(io::Error::other("the other PC stopped answering"));
                }
                other => other?,
            };
            let mut plain = vec![0; cipher.len()];
            let len = self
                .link
                .noise
                .read_message(self.received, &cipher, &mut plain)
                .map_err(io::Error::other)?;
            self.received += 1;
            plain.truncate(len);
            match plain.first() {
                Some(&DATA) => self.rest = plain.split_off(1),
                Some(&END) => {
                    return Err(io::Error::other(String::from_utf8_lossy(&plain[1..]).into_owned()));
                }
                _ => {}
            }
        }
        let len = buf.len().min(self.rest.len());
        buf[..len].copy_from_slice(&self.rest[..len]);
        self.rest.drain(..len);
        Ok(len)
    }
}

pub struct Outgoing(Arc<Link>);

impl Write for Outgoing {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = buf.len().min(CHUNK - 1);
        self.0.send(DATA, &buf[..len])?;
        Ok(len)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn link_up(stream: TcpStream, noise: HandshakeState) -> Res<(Incoming, Outgoing)> {
    stream.set_read_timeout(Some(SILENCE))?;
    stream.set_write_timeout(Some(SILENCE))?;
    let link = Arc::new(Link { stream, noise: noise.into_stateless_transport_mode()?, sent: Mutex::new(0) });
    // A dead network must not leave keys held: both sides give up after SILENCE without a beat.
    let beat = Arc::downgrade(&link);
    std::thread::spawn(move || {
        while let Some(link) = beat.upgrade() {
            if link.send(BEAT, &[]).is_err() {
                link.close();
                break;
            }
            drop(link);
            std::thread::sleep(BEAT_EVERY);
        }
    });
    Ok((Incoming { link: link.clone(), received: 0, rest: Vec::new() }, Outgoing(link)))
}

fn handshake_state(key: &Keypair, initiator: bool) -> Res<HandshakeState> {
    let builder = Builder::new(NOISE.parse()?).prologue(PROLOGUE)?.local_private_key(&key.private)?;
    Ok(if initiator { builder.build_initiator()? } else { builder.build_responder()? })
}

fn say(stream: &TcpStream, noise: &mut HandshakeState) -> Res<()> {
    let mut buf = [0; 256];
    let len = noise.write_message(&[], &mut buf)?;
    Ok(write_frame(stream, &buf[..len])?)
}

fn hear(stream: &TcpStream, noise: &mut HandshakeState) -> Res<()> {
    noise.read_message(&read_frame(stream)?, &mut [0; 65535])?;
    Ok(())
}

fn remote_number(noise: &HandshakeState) -> Res<u64> {
    number_of(noise.get_remote_static().ok_or("missing key")?)
}

fn prepare(stream: &TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))
}

// --- Viewer side ---

/// Calls out on every network card and returns the PCs that claim this number.
fn search(number: u64) -> Res<Vec<SocketAddr>> {
    let mut sockets = Vec::new();
    for card in if_addrs::get_if_addrs()? {
        let if_addrs::IfAddr::V4(card) = card.addr else { continue };
        let target = if card.ip.is_loopback() {
            card.ip
        } else {
            Ipv4Addr::from(u32::from(card.ip) | !u32::from(card.netmask))
        };
        if let Ok(socket) = UdpSocket::bind((card.ip, 0)) {
            socket.set_broadcast(true)?;
            socket.set_nonblocking(true)?;
            sockets.push((socket, target));
        }
    }
    let (ask, here) = (message(ASK, number), message(HERE, number));
    let mut found = Vec::new();
    // Three calls, because a broadcast can get lost.
    for _ in 0..3 {
        for (socket, target) in &sockets {
            let _ = socket.send_to(&ask, (*target, PORT));
        }
        let until = Instant::now() + Duration::from_millis(500);
        while Instant::now() < until {
            for (socket, _) in &sockets {
                let mut buf = [0; 32];
                while let Ok((len, from)) = socket.recv_from(&mut buf) {
                    if buf[..len] == here[..] && !found.contains(&from) && found.len() < 8 {
                        found.push(from);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        if !found.is_empty() {
            break;
        }
    }
    Ok(found)
}

fn message(kind: &[u8], number: u64) -> Vec<u8> {
    [kind, &number.to_be_bytes()].concat()
}

/// Returns once the other PC has let us in.
pub fn connect(number: u64, layout: &str, password: &str) -> Res<(Incoming, Outgoing)> {
    let key = device_key()?;
    let found = search(number)?;
    if found.is_empty() {
        return Err(format!("{} was not found on this network.", show_number(number)).into());
    }
    let mut error = "no answer".into();
    for address in found {
        match greet(&key, address, number) {
            Ok((mut incoming, mut outgoing)) => {
                outgoing.write_all(format!("{}\n{layout}\n{password}", device_name()).as_bytes())?;
                incoming.read_exact(&mut [0]).map_err(|e| match e.kind() {
                    ErrorKind::UnexpectedEof => "the other PC closed the connection".into(),
                    _ => e.to_string(),
                })?;
                return Ok((incoming, outgoing));
            }
            Err(e) => error = e,
        }
    }
    Err(error)
}

fn greet(key: &Keypair, address: SocketAddr, number: u64) -> Res<(Incoming, Outgoing)> {
    let stream = TcpStream::connect_timeout(&address, Duration::from_secs(5))?;
    prepare(&stream)?;
    let mut noise = handshake_state(key, true)?;
    say(&stream, &mut noise)?;
    hear(&stream, &mut noise)?;
    if remote_number(&noise)? != number {
        return Err("Another PC answers in place of this number: connection refused.".into());
    }
    say(&stream, &mut noise)?;
    link_up(stream, noise)
}

fn device_name() -> String {
    #[cfg(windows)]
    let name = std::env::var("COMPUTERNAME").ok();
    #[cfg(unix)]
    let name = fs::read_to_string("/etc/hostname").ok();
    clean_name(&name.unwrap_or_default())
}

/// The name comes from the other PC and is shown on screen.
fn clean_name(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(40).collect::<String>().trim().to_owned()
}

// --- Host side ---

pub struct Request {
    pub from: String,
    pub answer: Sender<bool>,
}

#[derive(Default)]
pub struct Visitors {
    /// Someone asks to come in.
    pub request: Option<Request>,
    /// Someone controls this PC.
    pub session: Option<(String, Arc<Link>)>,
}

pub struct Host {
    pub number: u64,
    pub visitors: Mutex<Visitors>,
    key: Keypair,
    /// Held while checking a password, so guesses are one at a time and slow.
    guess: Mutex<()>,
    busy: AtomicBool,
    open: AtomicUsize,
    changed: Box<dyn Fn() + Send + Sync>,
}

/// Starts answering on the local network. `changed` is called when `visitors` changes.
pub fn host(changed: impl Fn() + Send + Sync + 'static) -> Res<Arc<Host>> {
    let key = device_key()?;
    let taken = |e: io::Error| match e.kind() {
        ErrorKind::AddrInUse => "Ruby Remote is already open.".to_owned(),
        _ => format!("port {PORT}: {e}"),
    };
    let tcp = TcpListener::bind((Ipv4Addr::UNSPECIFIED, PORT)).map_err(taken)?;
    let udp = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, PORT)).map_err(taken)?;
    let host = Arc::new(Host {
        number: number_of(&key.public)?,
        visitors: Mutex::default(),
        key,
        guess: Mutex::new(()),
        busy: AtomicBool::new(false),
        open: AtomicUsize::new(0),
        changed: Box::new(changed),
    });
    let (ask, here) = (message(ASK, host.number), message(HERE, host.number));
    std::thread::spawn(move || {
        let mut buf = [0; 32];
        loop {
            match udp.recv_from(&mut buf) {
                Ok((len, from)) if buf[..len] == ask[..] && is_local(from.ip()) && !refuse_file().exists() => {
                    let _ = udp.send_to(&here, from);
                }
                Ok(_) => {}
                // Windows reports here that an earlier answer was not received.
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    });
    let shared = host.clone();
    std::thread::spawn(move || {
        for stream in tcp.incoming() {
            let Ok(stream) = stream else {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };
            let local = stream.peer_addr().is_ok_and(|a| is_local(a.ip()));
            if !local || refuse_file().exists() || shared.open.load(Ordering::SeqCst) >= 8 {
                continue;
            }
            shared.open.fetch_add(1, Ordering::SeqCst);
            let host = shared.clone();
            std::thread::spawn(move || {
                let _ = host.receive(stream);
                host.open.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    Ok(host)
}

fn is_local(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(ip) if ip.is_private() || ip.is_loopback() || ip.is_link_local())
}

impl Host {
    fn receive(&self, stream: TcpStream) -> Res<()> {
        prepare(&stream)?;
        let mut noise = handshake_state(&self.key, false)?;
        hear(&stream, &mut noise)?;
        say(&stream, &mut noise)?;
        hear(&stream, &mut noise)?;
        let number = remote_number(&noise)?;
        let (mut incoming, mut outgoing) = link_up(stream, noise)?;
        let link = outgoing.0.clone();

        let mut hello = [0; 1024];
        let len = incoming.read(&mut hello)?;
        let hello = String::from_utf8_lossy(&hello[..len]).into_owned();
        let mut parts = hello.splitn(3, '\n');
        let mut part = || parts.next().unwrap_or_default();
        let from = format!("{} ({})", show_number(number), clean_name(part()));
        let (layout, password) = (part(), part());
        if !LAYOUTS.iter().any(|l| l.0 == layout) {
            link.refuse("unknown keyboard layout");
            return Ok(());
        }
        if !password.is_empty() && !self.password_ok(password) {
            link.refuse("Wrong password.");
            return Ok(());
        }
        if self.busy.swap(true, Ordering::SeqCst) {
            link.refuse("This PC is busy with another connection.");
            return Ok(());
        }
        let result = if !password.is_empty() || self.accepted(&from, &link) {
            outgoing.write_all(&[1]).map_err(Into::into).and_then(|()| {
                self.visitors.lock().unwrap().session = Some((from, link.clone()));
                (self.changed)();
                serve(layout, incoming, outgoing)
            })
        } else {
            link.refuse("The connection was declined.");
            Ok(())
        };
        self.visitors.lock().unwrap().session = None;
        self.busy.store(false, Ordering::SeqCst);
        (self.changed)();
        if let Err(e) = &result {
            link.refuse(&e.to_string());
        }
        result
    }

    fn password_ok(&self, password: &str) -> bool {
        let _one_at_a_time = self.guess.lock().unwrap();
        let good = fs::read(password_file()).is_ok_and(|saved| {
            slow_hash(password.as_bytes(), &self.key.public).is_ok_and(|hash| saved == hash)
        });
        if !good {
            std::thread::sleep(Duration::from_secs(1));
        }
        good
    }

    fn accepted(&self, from: &str, link: &Link) -> bool {
        let (answer, answered) = channel();
        self.visitors.lock().unwrap().request = Some(Request { from: from.into(), answer });
        (self.changed)();
        let until = Instant::now() + ANSWER_TIME;
        let yes = loop {
            match answered.recv_timeout(Duration::from_millis(300)) {
                Ok(yes) => break yes,
                // The beat fails once the viewer has left.
                Err(_) if Instant::now() > until || link.send(BEAT, &[]).is_err() => break false,
                Err(_) => {}
            }
        };
        self.visitors.lock().unwrap().request = None;
        yes
    }
}


/// Runs `ruby-remote serve` and joins its input and output to the link.
fn serve(layout: &str, mut incoming: Incoming, mut outgoing: Outgoing) -> Res<()> {
    let mut command = Command::new(std::env::current_exe()?);
    command.args(["serve", layout]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(
        &mut command,
        windows_sys::Win32::System::Threading::CREATE_NO_WINDOW,
    );
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let log = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.read_to_end(&mut bytes);
        // The Windows encoder writes harmless warnings there.
        let text = String::from_utf8_lossy(&bytes);
        text.lines().filter(|l| !l.starts_with("[OpenH264]")).collect::<Vec<_>>().join("\n")
    });
    let video = std::thread::spawn(move || {
        let mut buf = vec![0; CHUNK - 1];
        while let Ok(len @ 1..) = stdout.read(&mut buf) {
            if outgoing.write_all(&buf[..len]).is_err() {
                return outgoing.0.close();
            }
        }
        outgoing.0.end(&log.join().unwrap_or_default());
        // Time for the viewer to read why, then do not let it keep the place.
        std::thread::sleep(Duration::from_secs(1));
        outgoing.0.close();
    });
    let _ = io::copy(&mut incoming, &mut stdin);
    // The server lets go of every key when its input closes. Kill it only if it hangs.
    drop(stdin);
    incoming.link.close();
    for _ in 0..20 {
        if child.try_wait()?.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    let _ = video.join();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(show_number(1_234_567_890), "1 234 567 890");
        assert_eq!(show_number(9_000_000_007), "9 000 000 007");
        assert_eq!(parse_number(" 1 234 567 890 "), Some(1_234_567_890));
        for bad in ["", "123", "0234567890", "12345678901", "+234567890", "12345abcde"] {
            assert_eq!(parse_number(bad), None, "{bad}");
        }
        let number = number_of(&[7; 32]).unwrap();
        assert_eq!(parse_number(&show_number(number)), Some(number));
        assert_ne!(number, number_of(&[8; 32]).unwrap());
    }

    #[test]
    fn link_checks_the_number_and_carries_bytes() {
        let key = || Builder::new(NOISE.parse().unwrap()).generate_keypair().unwrap();
        let (server, viewer) = (key(), key());
        let number = number_of(&server.public).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let thread = std::thread::spawn(move || {
            for attempt in 0..2 {
                let (stream, _) = listener.accept().unwrap();
                prepare(&stream).unwrap();
                let mut noise = handshake_state(&server, false).unwrap();
                hear(&stream, &mut noise).unwrap();
                say(&stream, &mut noise).unwrap();
                if attempt == 0 {
                    // The viewer leaves before showing its own key.
                    assert!(hear(&stream, &mut noise).is_err());
                    continue;
                }
                hear(&stream, &mut noise).unwrap();
                let (mut incoming, mut outgoing) = link_up(stream, noise).unwrap();
                let mut data = vec![0; 200_000];
                incoming.read_exact(&mut data).unwrap();
                outgoing.write_all(&data).unwrap();
                outgoing.0.refuse("done");
            }
        });
        assert!(greet(&viewer, address, number + 1).is_err());
        let (mut incoming, mut outgoing) = greet(&viewer, address, number).unwrap();
        let data: Vec<u8> = (0..200_000u32).map(|n| n as u8).collect();
        outgoing.write_all(&data).unwrap();
        let mut back = vec![0; data.len()];
        incoming.read_exact(&mut back).unwrap();
        assert!(back == data);
        assert_eq!(incoming.read(&mut back).unwrap_err().to_string(), "done");
        thread.join().unwrap();
    }
}
