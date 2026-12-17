use std::io::{self, Read, Seek, SeekFrom};

use crate::digest::Digest;

const BUF: usize = 64 * 1024;

/// Reads up to this size go through the cache.
const SMALL: usize = 4 * 1024;
const CACHE: usize = 32 * 1024;

/// A seekable input with a known length and bounds-checked reads.
///
/// Small reads come out of a cache, so walking thousands of chunk headers
/// through a `File` doesn't cost a seek and a system call each.
pub(crate) struct Source<R> {
    inner: R,
    len: u64,
    cache: Vec<u8>,
    cache_pos: u64,
}

impl<R: Read + Seek> Source<R> {
    pub fn new(mut inner: R) -> io::Result<Self> {
        let len = inner.seek(SeekFrom::End(0))?;
        Ok(Self {
            inner,
            len,
            cache: Vec::new(),
            cache_pos: 0,
        })
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    /// Read as much of `buf` as the file has from `pos`. Returns the count.
    pub fn read_upto(&mut self, pos: u64, buf: &mut [u8]) -> io::Result<usize> {
        if pos >= self.len {
            return Ok(0);
        }
        let n = (self.len - pos).min(buf.len() as u64) as usize;
        if n <= SMALL {
            let cached =
                pos >= self.cache_pos && pos + n as u64 <= self.cache_pos + self.cache.len() as u64;
            if !cached {
                let fill = (self.len - pos).min(CACHE as u64) as usize;
                self.cache.resize(fill, 0);
                self.inner.seek(SeekFrom::Start(pos))?;
                if let Err(e) = self.inner.read_exact(&mut self.cache) {
                    self.cache.clear();
                    return Err(e);
                }
                self.cache_pos = pos;
            }
            let off = (pos - self.cache_pos) as usize;
            buf[..n].copy_from_slice(&self.cache[off..off + n]);
            return Ok(n);
        }
        self.inner.seek(SeekFrom::Start(pos))?;
        self.inner.read_exact(&mut buf[..n])?;
        Ok(n)
    }

    pub fn read_exact_at(&mut self, pos: u64, buf: &mut [u8]) -> io::Result<()> {
        if self.read_upto(pos, buf)? < buf.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected end of file",
            ));
        }
        Ok(())
    }

    /// Read `n` bytes into a new buffer. Fails rather than allocating if the
    /// file is shorter than `n`, so a lying size field can't exhaust memory.
    pub fn read_vec(&mut self, pos: u64, n: u64) -> io::Result<Vec<u8>> {
        if n > self.len.saturating_sub(pos) {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected end of file",
            ));
        }
        let mut v = vec![0; n as usize];
        self.read_exact_at(pos, &mut v)?;
        Ok(v)
    }

    /// Call `f` on `[pos, pos + n)` in chunks whose length is a multiple of
    /// `align`. The range is clamped to the file, and a trailing partial
    /// `align` unit is dropped (half a sample frame isn't audio).
    pub fn visit(
        &mut self,
        pos: u64,
        n: u64,
        align: usize,
        mut f: impl FnMut(&[u8]) -> crate::Result<()>,
    ) -> crate::Result<()> {
        let align = align.max(1);
        let chunk = (BUF / align).max(1) * align;
        let n = n.min(self.len.saturating_sub(pos));
        let n = n - n % align as u64;
        let mut buf = vec![0u8; chunk];
        let mut done = 0u64;
        self.inner.seek(SeekFrom::Start(pos))?;
        while done < n {
            let take = (n - done).min(chunk as u64) as usize;
            self.inner.read_exact(&mut buf[..take])?;
            f(&buf[..take])?;
            done += take as u64;
        }
        Ok(())
    }

    /// Feed `[pos, pos + n)` to the digest, without a length prefix.
    pub fn copy_to(&mut self, pos: u64, n: u64, digest: &mut Digest) -> crate::Result<()> {
        self.visit(pos, n, 1, |b| {
            digest.update(b);
            Ok(())
        })
    }

    /// Feed `[pos, pos + n)` to the digest as a length-prefixed section.
    pub fn section(&mut self, pos: u64, n: u64, digest: &mut Digest) -> crate::Result<()> {
        let n = n.min(self.len.saturating_sub(pos));
        digest.update(&n.to_le_bytes());
        self.copy_to(pos, n, digest)
    }

    /// Look through `[from, to)` for a position where `f` says yes. `f` gets
    /// called at every position holding the byte `first`, with up to `ahead`
    /// bytes from there (fewer at the end of the file), and can read more
    /// itself. Returns the first position it said yes to.
    pub fn find(
        &mut self,
        from: u64,
        to: u64,
        first: u8,
        ahead: usize,
        mut f: impl FnMut(&mut Self, u64, &[u8]) -> crate::Result<bool>,
    ) -> crate::Result<Option<u64>> {
        let to = to.min(self.len);
        let mut buf = vec![0u8; BUF + ahead];
        let mut pos = from;
        while pos < to {
            let want = (to - pos).min(buf.len() as u64) as usize;
            let n = self.read_upto(pos, &mut buf[..want])?;
            if n == 0 {
                break;
            }
            // Keep `ahead` bytes back for the next round, unless this round
            // reached the end.
            let last = n < want || pos + n as u64 >= to;
            let step = if last { n } else { n.min(BUF) };
            for i in memchr_all(&buf[..step], first) {
                let end = (i + ahead).min(n);
                if f(self, pos + i as u64, &buf[i..end])? {
                    return Ok(Some(pos + i as u64));
                }
            }
            pos += step as u64;
        }
        Ok(None)
    }

    /// The underlying reader, positioned at `pos`.
    pub fn reader_at(&mut self, pos: u64) -> io::Result<&mut R> {
        self.inner.seek(SeekFrom::Start(pos))?;
        Ok(&mut self.inner)
    }
}

/// Every index in `b` holding `x`.
fn memchr_all(b: &[u8], x: u8) -> impl Iterator<Item = usize> + '_ {
    b.iter()
        .enumerate()
        .filter(move |&(_, &c)| c == x)
        .map(|(i, _)| i)
}
