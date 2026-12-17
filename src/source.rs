use std::io::{self, Read, Seek, SeekFrom};

use crate::digest::Digest;

const BUF: usize = 64 * 1024;

/// A seekable input with a known length and bounds-checked reads.
pub(crate) struct Source<R> {
    inner: R,
    len: u64,
}

impl<R: Read + Seek> Source<R> {
    pub fn new(mut inner: R) -> io::Result<Self> {
        let len = inner.seek(SeekFrom::End(0))?;
        Ok(Self { inner, len })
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

    /// The underlying reader, positioned at `pos`.
    pub fn reader_at(&mut self, pos: u64) -> io::Result<&mut R> {
        self.inner.seek(SeekFrom::Start(pos))?;
        Ok(&mut self.inner)
    }
}
