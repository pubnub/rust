use crate::{
    core::PubNubError,
    lib::alloc::{vec, vec::Vec},
};

/// Maximum cryptor identifier length.
const IDENTIFIER_LENGTH: usize = 4;

/// Legacy cryptor identifier.
const NULL_IDENTIFIER: &[u8; 4] = &[0x00u8; 4];

const SENTINEL: &[u8; 4] = b"PNED";

/// Maximum known header version.
///
/// It should be possible to process headers up to this version.
const MAX_VERSION: u8 = 1;

/// Size byte value which signals that the size is stored in the next two bytes.
const EXTENDED_SIZE_MARKER: usize = 255;

/// Cryptor data header.
///
/// This instance used to parse header from received data and encode into binary
/// for sending.
#[derive(Debug)]
pub(crate) enum CryptorHeader {
    V1 {
        /// Unique cryptor identifier.
        ///
        /// Identifier of the cryptor which has been used to encrypt data.
        identifier: [u8; 4],

        /// Size of cryptor-defined data.
        data_size: usize,
    },

    /// Cryptor data doesn't have header.
    None,
}

impl CryptorHeader {
    /// Create new crypto header.
    pub fn new(identifier: [u8; 4], cryptor_metadata: &Option<Vec<u8>>) -> Self {
        Self::V1 {
            data_size: cryptor_metadata
                .as_ref()
                .map(|metadata| metadata.len())
                .unwrap_or(0),
            identifier,
        }
    }

    /// Error for header which doesn't fit into received data.
    fn malformed() -> PubNubError {
        PubNubError::Decryption {
            details: "Decrypted data header is malformed.".into(),
        }
    }

    /// Overall header size.
    ///
    /// Full header size which includes:
    /// * sentinel
    /// * version
    /// * cryptor identifier
    /// * cryptor data size
    /// * cryptor-defined fields size.
    pub fn len(&self) -> usize {
        match self.data_size() {
            Some(size) => {
                SENTINEL.len()
                    + 1
                    + IDENTIFIER_LENGTH
                    + if size < EXTENDED_SIZE_MARKER { 1 } else { 3 }
                    + size
            }
            None => 0,
        }
    }

    /// Header version value.
    pub fn version(&self) -> u8 {
        match self {
            CryptorHeader::V1 { .. } => 1,
            _ => 0,
        }
    }

    /// Cryptor-defined data size.
    pub fn data_size(&self) -> Option<usize> {
        match self {
            CryptorHeader::V1 { data_size, .. } => Some(*data_size),
            _ => None,
        }
    }

    /// Cryptor identifier.
    pub fn identifier(&self) -> Option<[u8; 4]> {
        match self {
            CryptorHeader::V1 { identifier, .. } => {
                identifier.ne(NULL_IDENTIFIER).then_some(*identifier)
            }
            _ => None,
        }
    }
}

/// Encode composed header into binary array.
impl From<CryptorHeader> for Vec<u8> {
    fn from(value: CryptorHeader) -> Self {
        // Creating header only if specified.
        let Some(identifier) = value.identifier() else {
            return vec![];
        };

        let mut data = vec![0; value.len()];
        // Adding sentinel into header.
        data.splice(0..SENTINEL.len(), SENTINEL.to_vec());
        let mut pos = SENTINEL.len();

        // Adding header version.
        data[pos] = value.version();
        pos += 1;

        // Add cryptor identifier if it is not for legacy cryptor.
        identifier.ne(NULL_IDENTIFIER).then(|| {
            data.splice(pos..(pos + identifier.len()), identifier);
            pos += identifier.len();
        });

        // Adding cryptor header size.
        let header_size = value.data_size().unwrap_or(0);
        if header_size < 255 {
            data[pos] = header_size as u8;
        } else {
            data.splice(
                pos..(pos + 3),
                vec![255, (header_size >> 8) as u8, (header_size & 0xFF) as u8],
            );
        }

        data
    }
}

/// Decode and parse header from binary array.
impl TryFrom<&Vec<u8>> for CryptorHeader {
    type Error = PubNubError;

    fn try_from(value: &Vec<u8>) -> Result<Self, Self::Error> {
        // Data is too short to be encrypted. Assume legacy cryptor without
        // header.
        let Some(sentinel) = value.len().ge(&4).then(|| &value[0..4]) else {
            return Ok(Self::None);
        };

        // There is no sentinel. Assume legacy cryptor without header.
        if sentinel.ne(SENTINEL) {
            return Ok(Self::None);
        }

        let Some(version) = value.len().ge(&5).then(|| &value[4]) else {
            return Err(Self::malformed());
        };

        // Check whether version is within known range.
        if *version == 0 || *version > MAX_VERSION {
            return Err(PubNubError::UnknownCryptor {
                details: "Decrypting data created by unknown cryptor.".into(),
            });
        }

        // Retrieving cryptor identifier.
        let mut pos = 5 + IDENTIFIER_LENGTH;
        let Some(identifier) = value.len().ge(&pos).then(|| {
            let mut identifier: [u8; 4] = [0; 4];
            identifier.copy_from_slice(&value[5..pos]);
            identifier
        }) else {
            return Err(Self::malformed());
        };

        // Retrieving cryptor-defined data size.
        let Some(&size_byte) = value.get(pos) else {
            return Err(Self::malformed());
        };
        let mut header_size = size_byte as usize;
        pos += 1;
        if header_size == EXTENDED_SIZE_MARKER {
            // `pos` never exceeds `value.len()` here, so subtraction can't underflow.
            let Some(size_bytes) = value
                .len()
                .ge(&(pos + 2))
                .then(|| [value[pos], value[pos + 1]])
            else {
                return Err(Self::malformed());
            };
            header_size = u16::from_be_bytes(size_bytes) as usize;
            pos += 2;

            // Extended size is used only for sizes which can't fit into a single
            // byte. Otherwise, `len()` would disagree with the consumed bytes.
            if header_size < EXTENDED_SIZE_MARKER {
                return Err(Self::malformed());
            }
        }

        // Cryptor-defined data should be fully present in the payload.
        // `pos` never exceeds `value.len()` here, so subtraction can't underflow.
        if value.len() - pos < header_size {
            return Err(Self::malformed());
        }

        // Construct header basing on version passed in payload.
        Ok(match version {
            &1 => Self::V1 {
                data_size: header_size,
                identifier,
            },
            _ => Self::None,
        })
    }
}

#[cfg(test)]
mod it_should {
    use super::*;

    fn header(prefix: &[u8], payload_len: usize) -> Vec<u8> {
        let mut data = prefix.to_vec();
        data.extend(vec![0u8; payload_len]);
        data
    }

    #[test]
    fn reject_truncated_header() {
        for payload in [
            &b"PNED"[..],
            b"PNED\x01",
            b"PNED\x01ACR",
            b"PNED\x01ACRH",
            b"PNED\x01ACRH\xff",
            b"PNED\x01ACRH\xff\x01",
        ] {
            assert!(
                matches!(
                    CryptorHeader::try_from(&payload.to_vec()),
                    Err(PubNubError::Decryption { .. })
                ),
                "{payload:?} should be rejected"
            );
        }
    }

    #[test]
    fn reject_cryptor_data_size_beyond_payload() {
        for payload in [
            header(b"PNED\x01ACRH\x10", 0),
            header(b"PNED\x01ACRH\x10", 15),
            header(b"PNED\x01ACRH\xff\xff\xff", 0),
            header(b"PNED\x01ACRH\xff\x01\x2c", 299),
            header(b"PNED\x01\0\0\0\0\x10", 0),
        ] {
            assert!(
                matches!(
                    CryptorHeader::try_from(&payload),
                    Err(PubNubError::Decryption { .. })
                ),
                "{payload:?} should be rejected"
            );
        }
    }

    #[test]
    fn reject_non_canonical_extended_size() {
        let payload = header(b"PNED\x01ACRH\xff\x00\x10", 32);
        assert!(matches!(
            CryptorHeader::try_from(&payload),
            Err(PubNubError::Decryption { .. })
        ));
    }

    #[test]
    fn parse_extended_header_size() {
        let payload = header(b"PNED\x01ABCD\xff\x01\x2c", 300);
        let parsed = CryptorHeader::try_from(&payload).expect("Header should be parsed");

        assert_eq!(parsed.data_size(), Some(300));
        assert_eq!(parsed.len(), 312);
        assert_eq!(parsed.len(), payload.len());
    }

    #[test]
    fn parse_encoded_extended_header() {
        let mut payload: Vec<u8> = CryptorHeader::new(*b"ABCD", &Some(vec![0u8; 300])).into();
        // Encoded header already reserves space for cryptor-defined data.
        payload.extend(b"ciphertext");
        let parsed = CryptorHeader::try_from(&payload).expect("Header should be parsed");

        assert_eq!(parsed.data_size(), Some(300));
        assert_eq!(parsed.len(), payload.len() - b"ciphertext".len());
    }

    #[test]
    fn accept_header_ending_at_payload_end() {
        let payload = b"PNED\x01ABCD\x03abc".to_vec();
        let parsed = CryptorHeader::try_from(&payload).expect("Header should be parsed");

        assert_eq!(parsed.len(), payload.len());
    }

    #[test]
    fn treat_payload_without_header_as_legacy() {
        for payload in [b"abc".to_vec(), b"PNEX\x01".to_vec()] {
            assert!(matches!(
                CryptorHeader::try_from(&payload),
                Ok(CryptorHeader::None)
            ));
        }
    }
}
