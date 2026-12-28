//! The Secret Service's `dh-ietf1024-sha256-aes128-cbc-pkcs7` transfer
//! session, on RustCrypto crates (`crypto-bigint`, `sha2`, `hkdf`,
//! `aes`, `cbc`). No other crate names them.

use crate::secret_session::{BLOCK_LEN, Encrypted, KEY_LEN, PUBLIC_KEY_LEN};
use aes::Aes128;
use cbc::cipher::block_padding::{Pkcs7, RawPadding};
use cbc::cipher::generic_array::GenericArray;
use cbc::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use crypto_bigint::modular::runtime_mod::{DynResidue, DynResidueParams};
use crypto_bigint::{Encoding, U1024};
use sha2::Sha256;
use std::io;
use std::mem::ManuallyDrop;

/// The 1024-bit MODP group (RFC 2409 section 6.2, Oakley group 2), the
/// prime the Secret Service specification names. Its generator is 2.
const PRIME: U1024 = U1024::from_be_hex(concat!(
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD1",
    "29024E088A67CC74020BBEA63B139B22514A08798E3404DD",
    "EF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245",
    "E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED",
    "EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE65381",
    "FFFFFFFFFFFFFFFF",
));
const GENERATOR: U1024 = U1024::from_u8(2);

/// Zeroes `value`'s bytes in a way the compiler may not remove.
///
/// # Safety
///
/// Unless all-zero bytes are a valid `T`, the caller must never use or drop
/// `value` again (keep it in a `ManuallyDrop`). `T` must own no heap memory
/// or other resource, which skipping its drop would leak.
unsafe fn zero_value<T>(value: &mut T) {
    let start = (value as *mut T).cast::<u8>();
    for offset in 0..std::mem::size_of::<T>() {
        // SAFETY: `offset` is inside `value`, which the caller lends
        // exclusively; writing bytes needs no initialised memory.
        unsafe { std::ptr::write_volatile(start.add(offset), 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

fn zero_number(number: &mut U1024) {
    // SAFETY: zero is a valid `U1024`, a plain array of words.
    unsafe { zero_value(number) };
}

/// Zeroes and forgets a cipher or hash state, whose memory holds key
/// material and which none of these crates wipe without their `zeroize`
/// feature.
fn zero_state<T>(mut state: ManuallyDrop<T>) {
    // SAFETY: `state` is never used again and never dropped; the cipher and
    // hash states here are fixed-size arrays that own nothing.
    unsafe { zero_value(&mut *state) };
}

/// `base` to the power `exponent` modulo [`PRIME`], in constant time.
fn power(base: &U1024, exponent: &U1024) -> U1024 {
    let params = DynResidueParams::new(&PRIME);
    let mut residue = DynResidue::new(base, params).pow(exponent);
    let result = residue.retrieve();
    // SAFETY: `residue` is not used again, and dropping a zeroed residue
    // (plain words, no destructor) is sound.
    unsafe { zero_value(&mut residue) };
    result
}

/// Our half of a Diffie-Hellman exchange. The private exponent is zeroed
/// when it is dropped.
pub struct KeyPair {
    private: U1024,
    public: [u8; PUBLIC_KEY_LEN],
}

impl KeyPair {
    pub fn generate() -> io::Result<Self> {
        let mut bytes = [0; PUBLIC_KEY_LEN];
        crate::platform::random::fill(&mut bytes)?;
        let private = U1024::from_be_slice(&bytes);
        crate::secret::zeroize(&mut bytes);
        Ok(Self::from_private(private))
    }

    fn from_private(private: U1024) -> Self {
        let public = power(&GENERATOR, &private).to_be_bytes();
        Self { private, public }
    }

    pub fn public_key(&self) -> &[u8] {
        &self.public
    }

    pub fn derive(self, peer_public: &[u8]) -> io::Result<SessionKey> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid peer public key");
        if peer_public.len() > PUBLIC_KEY_LEN {
            return Err(invalid());
        }
        let mut padded = [0; PUBLIC_KEY_LEN];
        padded[PUBLIC_KEY_LEN - peer_public.len()..].copy_from_slice(peer_public);
        let peer = U1024::from_be_slice(&padded);
        // 1 < y < p - 1: anything else forces a known shared secret.
        if peer <= U1024::ONE || peer >= PRIME.wrapping_sub(&U1024::ONE) {
            return Err(invalid());
        }
        let mut shared = power(&peer, &self.private);
        // The shared secret as big-endian bytes padded to the prime's
        // length, as libsecret and gnome-keyring use it.
        let mut ikm = shared.to_be_bytes();
        zero_number(&mut shared);
        let key = derive_key(&ikm);
        crate::secret::zeroize(&mut ikm);
        Ok(SessionKey { key })
    }
}

impl Drop for KeyPair {
    fn drop(&mut self) {
        zero_number(&mut self.private);
    }
}

/// HKDF-SHA256 with no salt and no info, to [`KEY_LEN`] bytes.
fn derive_key(ikm: &[u8]) -> [u8; KEY_LEN] {
    let hkdf = ManuallyDrop::new(hkdf::Hkdf::<Sha256>::new(None, ikm));
    let mut key = [0; KEY_LEN];
    hkdf.expand(&[], &mut key)
        .expect("16 bytes is a valid HKDF-SHA256 length");
    zero_state(hkdf);
    key
}

/// The AES-128 key one session encrypts with, zeroed when dropped.
pub struct SessionKey {
    key: [u8; KEY_LEN],
}

impl SessionKey {
    pub fn encrypt(&self, plaintext: &[u8]) -> io::Result<Encrypted> {
        let mut iv = [0; BLOCK_LEN];
        crate::platform::random::fill(&mut iv)?;
        Ok(Encrypted {
            ciphertext: encrypt_with_iv(&self.key, &iv, plaintext),
            iv,
        })
    }

    pub fn decrypt(&self, iv: &[u8], ciphertext: &[u8]) -> io::Result<Vec<u8>> {
        decrypt_with_key(&self.key, iv, ciphertext)
    }
}

impl Drop for SessionKey {
    fn drop(&mut self) {
        crate::secret::zeroize(&mut self.key);
    }
}

fn encrypt_with_iv(key: &[u8; KEY_LEN], iv: &[u8; BLOCK_LEN], plaintext: &[u8]) -> Vec<u8> {
    let full = plaintext.len() / BLOCK_LEN * BLOCK_LEN;
    let mut buffer = Vec::with_capacity(full + BLOCK_LEN);
    buffer.extend_from_slice(plaintext);
    // PKCS#7 always adds padding: a whole block when the text fills its
    // last one.
    buffer.resize(full + BLOCK_LEN, 0);
    Pkcs7::raw_pad(&mut buffer[full..], plaintext.len() - full);
    let mut cipher = ManuallyDrop::new(cbc::Encryptor::<Aes128>::new(key.into(), iv.into()));
    for block in buffer.chunks_exact_mut(BLOCK_LEN) {
        cipher.encrypt_block_mut(GenericArray::from_mut_slice(block));
    }
    zero_state(cipher);
    buffer
}

fn decrypt_with_key(key: &[u8; KEY_LEN], iv: &[u8], ciphertext: &[u8]) -> io::Result<Vec<u8>> {
    let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
    if iv.len() != BLOCK_LEN {
        return Err(invalid("the secret's IV is not one block"));
    }
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(BLOCK_LEN) {
        return Err(invalid("the secret is not whole cipher blocks"));
    }
    let mut buffer = ciphertext.to_vec();
    let mut cipher = ManuallyDrop::new(cbc::Decryptor::<Aes128>::new(
        key.into(),
        GenericArray::from_slice(iv),
    ));
    for block in buffer.chunks_exact_mut(BLOCK_LEN) {
        cipher.decrypt_block_mut(GenericArray::from_mut_slice(block));
    }
    zero_state(cipher);
    let last = buffer.len() - BLOCK_LEN;
    let unpadded = Pkcs7::raw_unpad(&buffer[last..]).map(<[u8]>::len);
    let Ok(kept) = unpadded else {
        crate::secret::zeroize(&mut buffer);
        return Err(invalid("the secret's padding is invalid"));
    };
    // Wipe the padding bytes before they leave the buffer's length.
    let len = last + kept;
    crate::secret::zeroize(&mut buffer[len..]);
    buffer.truncate(len);
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn hkdf_matches_rfc_5869_without_salt_or_info() {
        // RFC 5869 test case 3 (SHA-256, empty salt and info), first 16
        // bytes of its OKM.
        assert_eq!(
            derive_key(&[0x0b; 22]).to_vec(),
            hex("8da4e775a563c18f715f802a063c5a31")
        );
    }

    #[test]
    fn aes_cbc_matches_sp_800_38a_and_pads_whole_blocks() {
        // NIST SP 800-38A F.2.1 (CBC-AES128.Encrypt), first two blocks.
        let key: [u8; 16] = hex("2b7e151628aed2a6abf7158809cf4f3c").try_into().unwrap();
        let iv: [u8; 16] = hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap();
        let plaintext = hex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51");
        let ciphertext = encrypt_with_iv(&key, &iv, &plaintext);
        assert_eq!(ciphertext.len(), 48, "a full padding block follows");
        assert_eq!(
            ciphertext[..32],
            hex("7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2")
        );
        assert_eq!(decrypt_with_key(&key, &iv, &ciphertext).unwrap(), plaintext);
        for len in [0, 1, 15, 17] {
            let text = vec![7; len];
            let sealed = encrypt_with_iv(&key, &iv, &text);
            assert_eq!(sealed.len(), (len / 16 + 1) * 16);
            assert_eq!(decrypt_with_key(&key, &iv, &sealed).unwrap(), text);
        }
        let mut tampered = ciphertext.clone();
        tampered[47] ^= 0x01;
        assert!(decrypt_with_key(&key, &iv, &tampered).is_err());
        assert!(decrypt_with_key(&key, &iv[..8], &ciphertext).is_err());
        assert!(decrypt_with_key(&key, &iv, &ciphertext[..20]).is_err());
        assert!(decrypt_with_key(&key, &iv, &[]).is_err());
    }

    #[test]
    fn public_keys_are_powers_of_two_padded_to_the_prime() {
        let mut expected = [0; PUBLIC_KEY_LEN];
        expected[PUBLIC_KEY_LEN - 1] = 2;
        assert_eq!(KeyPair::from_private(U1024::ONE).public_key(), expected);
        expected[PUBLIC_KEY_LEN - 1] = 0;
        expected[PUBLIC_KEY_LEN - 2] = 1;
        assert_eq!(
            KeyPair::from_private(U1024::from_u8(8)).public_key(),
            expected,
            "2^8 = 256"
        );
        // 2^(p-1) = 1 (Fermat), which only holds when PRIME is prime and
        // the modular power is right.
        let one = power(&GENERATOR, &PRIME.wrapping_sub(&U1024::ONE));
        assert_eq!(one, U1024::ONE);
    }

    #[test]
    fn both_sides_of_an_exchange_derive_one_key() {
        let ours = KeyPair::generate().unwrap();
        let theirs = KeyPair::generate().unwrap();
        assert_ne!(ours.public_key(), theirs.public_key());
        let our_public = ours.public_key().to_vec();
        // A peer may send its key without leading zero bytes.
        let their_public = theirs.public_key().to_vec();
        let trimmed = &their_public[their_public.iter().take_while(|&&b| b == 0).count()..];
        let ours = ours.derive(trimmed).unwrap();
        let theirs = theirs.derive(&our_public).unwrap();
        assert_eq!(ours.key, theirs.key);
        let sealed = ours.encrypt(b"application key").unwrap();
        assert_eq!(
            theirs.decrypt(&sealed.iv, &sealed.ciphertext).unwrap(),
            b"application key"
        );
        let again = ours.encrypt(b"application key").unwrap();
        assert_ne!(sealed.iv, again.iv, "every secret gets its own IV");
    }

    #[test]
    fn degenerate_peer_keys_are_refused() {
        let p_minus_one = PRIME.wrapping_sub(&U1024::ONE).to_be_bytes();
        for peer in [
            vec![],
            vec![0],
            vec![1],
            p_minus_one.to_vec(),
            PRIME.to_be_bytes().to_vec(),
            vec![0xff; PUBLIC_KEY_LEN],
            vec![1; PUBLIC_KEY_LEN + 1],
        ] {
            assert!(KeyPair::generate().unwrap().derive(&peer).is_err());
        }
    }
}
