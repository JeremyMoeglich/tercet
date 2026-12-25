//! Messages in one direction of a connection. All of them are one compressed
//! stream, so whatever was sent before costs next to nothing when most of it
//! is sent again.
use anyhow::{Context, Result, ensure};
use serde::{Serialize, de::DeserializeOwned};
use std::io::{BufReader, ErrorKind, Read, Write};

/// Comes before the first message, on a line of its own. A login shell may
/// have printed something else until then.
pub const START: &str = "tercet --stdio ";

// Both ends keep this much of what was sent, as a power of two. Several large
// files in both versions fit.
const WINDOW: u32 = 24;
const LARGEST: u32 = 16 << 20;

pub struct Sender<W: Write>(zstd::Encoder<'static, Counted<W>>);

struct Counted<W> {
    out: W,
    sent: usize,
}

impl<W: Write> Write for Counted<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.out.write(buf)?;
        self.sent += n;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

impl<W: Write> Sender<W> {
    pub fn new(out: W) -> Result<Self> {
        let out = Counted { out, sent: 0 };
        let mut stream = zstd::Encoder::new(out, zstd::DEFAULT_COMPRESSION_LEVEL)?;
        stream.window_log(WINDOW)?;
        // Otherwise it only looks through the last two megabytes.
        stream.long_distance_matching(true)?;
        Ok(Self(stream))
    }

    /// The contents of files go beside the message, as they are.
    pub fn send(&mut self, message: &impl Serialize, body: &[u8]) -> Result<usize> {
        let before = self.0.get_ref().sent;
        let head = serde_json::to_vec(message)?;
        for part in [&head[..], body] {
            let len = u32::try_from(part.len()).ok().filter(|n| *n <= LARGEST);
            let len = len.context("Too much for one message")?;
            self.0.write_all(&len.to_le_bytes())?;
        }
        self.0.write_all(&head)?;
        self.0.write_all(body)?;
        self.0.flush()?;
        Ok(self.0.get_ref().sent - before)
    }
}

pub struct Receiver<R: Read>(zstd::Decoder<'static, BufReader<R>>);

impl<R: Read> Receiver<R> {
    pub fn new(input: R) -> Result<Self> {
        Ok(Self(zstd::Decoder::new(input)?))
    }

    /// None once the other end is gone, also if that cut a message short.
    pub fn receive<T: DeserializeOwned>(&mut self) -> Result<Option<(T, Vec<u8>)>> {
        let mut lengths = [0; 8];
        if !self.fill(&mut lengths)? {
            return Ok(None);
        }
        let [head, body] = [0, 4].map(|i| {
            let len = lengths[i..i + 4].try_into().unwrap();
            u32::from_le_bytes(len)
        });
        ensure!(head.max(body) <= LARGEST, "Not a message from Tercet");
        let mut head = vec![0; head as usize];
        let mut body = vec![0; body as usize];
        if !self.fill(&mut head)? || !self.fill(&mut body)? {
            return Ok(None);
        }
        let message = serde_json::from_slice(&head).context("Not a message from Tercet")?;
        Ok(Some((message, body)))
    }

    fn fill(&mut self, buf: &mut [u8]) -> Result<bool> {
        match self.0.read_exact(buf) {
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => Ok(false),
            read => Ok(read.map(|()| true)?),
        }
    }
}

#[test]
fn a_file_that_is_sent_again_costs_next_to_nothing() -> Result<()> {
    // Lines that hardly compress on their own.
    let mut state = 1u64;
    let mut file = |lines: usize| -> Vec<u8> {
        let mut line = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            format!("{state:016x}\n")
        };
        (0..lines).flat_map(|_| line().into_bytes()).collect()
    };
    let first = file(4000);
    let mut again = first.clone();
    again.splice(30_000..30_000, *b"an edit\n");
    let mut out = Sender::new(vec![])?;
    let mut sizes = vec![];
    for body in [&first, &file(200_000), &again] {
        sizes.push(out.send(&"file", body)?);
    }
    assert!(sizes[0] > 25_000 && sizes[2] < 200, "{sizes:?}");
    // Each message arrives as soon as it is sent, whatever becomes of the rest.
    let sent = &out.0.get_ref().out;
    let cut = sent.len() - 10;
    let mut input = Receiver::new(&sent[..cut])?;
    let mut next = || input.receive::<String>();
    assert_eq!(next()?.unwrap().1, first);
    assert_eq!(next()?.unwrap().0, "file");
    assert!(next()?.is_none());
    Ok(())
}
