use sha2::Digest as _;

/// The hash function.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Algorithm {
    /// Fast. This is the default.
    #[default]
    Blake3,
    /// For when everything else you run already uses SHA-256.
    Sha256,
}

impl Algorithm {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Algorithm::Blake3 => "blake3",
            Algorithm::Sha256 => "sha256",
        }
    }
}

pub(crate) enum Digest {
    Blake3(Box<blake3::Hasher>),
    Sha256(sha2::Sha256),
}

impl Digest {
    pub fn new(algorithm: Algorithm) -> Self {
        match algorithm {
            Algorithm::Blake3 => Digest::Blake3(Box::new(blake3::Hasher::new())),
            Algorithm::Sha256 => Digest::Sha256(sha2::Sha256::new()),
        }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        match self {
            Digest::Blake3(h) => {
                h.update(bytes);
            }
            Digest::Sha256(h) => h.update(bytes),
        }
    }

    /// Feed a length-prefixed section, so that section boundaries can't get
    /// mixed up (`"ab" + "c"` must not hash like `"a" + "bc"`).
    pub fn section(&mut self, bytes: &[u8]) {
        self.update(&(bytes.len() as u64).to_le_bytes());
        self.update(bytes);
    }

    pub fn finalize(self) -> Vec<u8> {
        match self {
            Digest::Blake3(h) => h.finalize().as_bytes().to_vec(),
            Digest::Sha256(h) => h.finalize().to_vec(),
        }
    }
}
