//! Pairing-key authenticated handshake and the frame ciphers.
//!
//! Handshake (on the TCP connection, the dialer is "client"):
//!   both  → `SKVM` ‖ version ‖ X25519 ephemeral public key ‖ 16 random bytes
//!   master = HMAC(SHA256("smoothkvm/psk/v1" ‖ pairing key), DH ‖ transcript)
//!   client → HMAC(master, "confirm-c")   (the hub checks it first and drops
//!   hub    → HMAC(master, "confirm-s")    the link on a wrong pairing key)
//! Then every TCP frame is ChaCha20-Poly1305 with a per-direction key and a
//! counter nonce; UDP packets use their own keys, carry the counter in the
//! clear and are accepted only when newer than the last one (replays and
//! late pointer moves are dropped alike).

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use x25519_dalek::{PublicKey, StaticSecret};

type HmacSha = Hmac<Sha256>;

const MAGIC: &[u8; 4] = b"SKVM";
const HELLO_LEN: usize = 4 + 2 + 32 + 16;

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("OS random generator");
    b
}

/// A fresh pairing key: 20 characters from an unambiguous alphabet in
/// groups of five (about 100 bits).
pub fn new_pairing_key() -> String {
    const A: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
    let r: [u8; 20] = random();
    let mut s = String::new();
    for (i, b) in r.iter().enumerate() {
        if i > 0 && i % 5 == 0 {
            s.push('-');
        }
        s.push(A[(*b as usize) % A.len()] as char);
    }
    s
}

/// The pairing key as typed: case, spaces and dashes do not matter.
pub fn normalize_key(k: &str) -> String {
    k.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_uppercase()).collect()
}

fn psk(pairing: &str) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"smoothkvm/psk/v1");
    h.update(normalize_key(pairing).as_bytes());
    h.finalize().into()
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut m = <HmacSha as Mac>::new_from_slice(key).expect("hmac key");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().into()
}

/// A short tag that lets LAN discovery answer only machines with the same
/// pairing key (it reveals nothing usable about the key).
pub fn discovery_tag(pairing: &str) -> [u8; 8] {
    let t = hmac(&psk(pairing), &[b"discovery"]);
    t[..8].try_into().unwrap()
}

/// Keys of one session.
pub struct Session {
    pub tx: Sealer,
    pub rx: Opener,
    pub udp_tx: Sealer,
    pub udp_rx: UdpOpener,
    /// Names the session in UDP packets.
    pub sid: [u8; 8],
}

#[derive(Debug)]
pub enum HandshakeError {
    Io(std::io::Error),
    NotSmoothKvm,
    Version(u16),
    WrongKey,
}

impl std::fmt::Display for HandshakeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HandshakeError::Io(e) => write!(f, "{e}"),
            HandshakeError::NotSmoothKvm => f.write_str("the other side is not SmoothKVM"),
            HandshakeError::Version(v) => write!(f, "the other side speaks protocol version {v}"),
            HandshakeError::WrongKey => f.write_str("pairing keys do not match"),
        }
    }
}

impl From<std::io::Error> for HandshakeError {
    fn from(e: std::io::Error) -> Self {
        HandshakeError::Io(e)
    }
}

/// Run the handshake on `s`. `client`: we dialed.
pub fn handshake<S: Read + Write>(s: &mut S, pairing: &str, client: bool) -> Result<Session, HandshakeError> {
    let secret = StaticSecret::from(random::<32>());
    let public = PublicKey::from(&secret);
    let mut mine = Vec::with_capacity(HELLO_LEN);
    mine.extend_from_slice(MAGIC);
    mine.extend_from_slice(&crate::proto::VERSION.to_le_bytes());
    mine.extend_from_slice(public.as_bytes());
    mine.extend_from_slice(&random::<16>());
    s.write_all(&mine)?;
    s.flush()?;
    let mut theirs = [0u8; HELLO_LEN];
    s.read_exact(&mut theirs)?;
    if &theirs[..4] != MAGIC {
        return Err(HandshakeError::NotSmoothKvm);
    }
    let v = u16::from_le_bytes([theirs[4], theirs[5]]);
    if v != crate::proto::VERSION {
        return Err(HandshakeError::Version(v));
    }
    let their_pub: [u8; 32] = theirs[6..38].try_into().unwrap();
    let dh = secret.diffie_hellman(&PublicKey::from(their_pub));
    let (ch, sh): (&[u8], &[u8]) = if client { (&mine, &theirs) } else { (&theirs, &mine) };
    let master = hmac(&psk(pairing), &[b"master", dh.as_bytes(), ch, sh]);
    let k = |label: &[u8]| hmac(&master, &[label]);
    let (cc, cs) = (k(b"confirm-c"), k(b"confirm-s"));
    if client {
        s.write_all(&cc)?;
        s.flush()?;
        let mut got = [0u8; 32];
        s.read_exact(&mut got).map_err(|_| HandshakeError::WrongKey)?;
        if !ct_eq(&got, &cs) {
            return Err(HandshakeError::WrongKey);
        }
    } else {
        let mut got = [0u8; 32];
        s.read_exact(&mut got)?;
        if !ct_eq(&got, &cc) {
            return Err(HandshakeError::WrongKey);
        }
        s.write_all(&cs)?;
        s.flush()?;
    }
    let (c2s, s2c, uc2s, us2c) = (k(b"c2s"), k(b"s2c"), k(b"udp-c2s"), k(b"udp-s2c"));
    let (tx, rx, utx, urx) = if client { (c2s, s2c, uc2s, us2c) } else { (s2c, c2s, us2c, uc2s) };
    Ok(Session {
        tx: Sealer::new(&tx),
        rx: Opener::new(&rx),
        udp_tx: Sealer::new(&utx),
        udp_rx: UdpOpener { inner: Opener::new(&urx), last: None },
        sid: k(b"sid")[..8].try_into().unwrap(),
    })
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn nonce(n: u64) -> Nonce {
    let mut b = [0u8; 12];
    b[4..].copy_from_slice(&n.to_le_bytes());
    Nonce::from(b)
}

pub struct Sealer {
    c: ChaCha20Poly1305,
    pub n: u64,
}

impl Sealer {
    fn new(k: &[u8; 32]) -> Sealer {
        Sealer { c: ChaCha20Poly1305::new(Key::from_slice(k)), n: 0 }
    }
    /// Seal the next frame; returns (counter, ciphertext).
    pub fn seal(&mut self, plain: &[u8], aad: &[u8]) -> (u64, Vec<u8>) {
        let n = self.n;
        self.n += 1;
        let ct = self.c.encrypt(&nonce(n), Payload { msg: plain, aad }).expect("encrypt");
        (n, ct)
    }
}

pub struct Opener {
    c: ChaCha20Poly1305,
    pub n: u64,
}

impl Opener {
    fn new(k: &[u8; 32]) -> Opener {
        Opener { c: ChaCha20Poly1305::new(Key::from_slice(k)), n: 0 }
    }
    /// Open the next in-order frame (TCP).
    pub fn open(&mut self, ct: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
        let p = self.c.decrypt(&nonce(self.n), Payload { msg: ct, aad }).ok()?;
        self.n += 1;
        Some(p)
    }
    fn open_at(&self, n: u64, ct: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
        self.c.decrypt(&nonce(n), Payload { msg: ct, aad }).ok()
    }
}

pub struct UdpOpener {
    inner: Opener,
    last: Option<u64>,
}

impl UdpOpener {
    /// Open packet `n`; only a counter newer than every one before is taken.
    pub fn open(&mut self, n: u64, ct: &[u8], aad: &[u8]) -> Option<Vec<u8>> {
        if self.last.is_some_and(|l| n <= l) {
            return None;
        }
        let p = self.inner.open_at(n, ct, aad)?;
        self.last = Some(n);
        Some(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    fn pair(kc: &'static str, ks: &'static str) -> (Result<Session, HandshakeError>, Result<Session, HandshakeError>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = l.local_addr().unwrap();
        let h = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            handshake(&mut s, ks, false)
        });
        let mut c = TcpStream::connect(a).unwrap();
        let rc = handshake(&mut c, kc, true);
        drop(c);
        (rc, h.join().unwrap())
    }

    #[test]
    fn same_key_talks() {
        let (c, s) = pair("abcde-fghij", "ABCDE FGHIJ");
        let (mut c, mut s) = (c.unwrap(), s.unwrap());
        assert_eq!(c.sid, s.sid);
        let (_, ct) = c.tx.seal(b"hello", b"");
        assert_eq!(s.rx.open(&ct, b"").unwrap(), b"hello");
        let (_, ct2) = s.tx.seal(b"back", b"");
        assert_eq!(c.rx.open(&ct2, b"").unwrap(), b"back");
        // UDP: newer only.
        let (n1, p1) = c.udp_tx.seal(b"m1", b"x");
        let (n2, p2) = c.udp_tx.seal(b"m2", b"x");
        assert_eq!(s.udp_rx.open(n2, &p2, b"x").unwrap(), b"m2");
        assert!(s.udp_rx.open(n1, &p1, b"x").is_none());
        assert!(s.udp_rx.open(n2, &p2, b"x").is_none());
    }

    #[test]
    fn wrong_key_fails() {
        let (c, s) = pair("AAAAA", "BBBBB");
        assert!(c.is_err());
        assert!(matches!(s, Err(HandshakeError::WrongKey)));
    }

    #[test]
    fn pairing_keys_look_right() {
        let k = new_pairing_key();
        assert_eq!(k.len(), 23);
        assert_eq!(normalize_key(&k).len(), 20);
    }
}
