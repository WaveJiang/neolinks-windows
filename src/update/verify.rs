//! A signed manifest pins the exact installer even during the unsigned preview period.
use std::{fs::File, os::windows::io::AsRawHandle, path::Path};
use windows::{
    core::{Owned, HSTRING, PCWSTR},
    Win32::{
        Foundation::{HANDLE, HWND},
        Security::{Cryptography::*, WinTrust::*},
    },
};

const PUBLIC: &str = include_str!("../../assets/update-public-key.hex");

fn algorithm(name: PCWSTR) -> Option<Owned<BCRYPT_ALG_HANDLE>> {
    let mut handle = BCRYPT_ALG_HANDLE::default();
    unsafe {
        BCryptOpenAlgorithmProvider(&mut handle, name, PCWSTR::null(), Default::default())
            .ok()
            .ok()?;
        Some(Owned::new(handle))
    }
}

pub(super) fn hash(bytes: &[u8]) -> Option<[u8; 32]> {
    let provider = algorithm(BCRYPT_SHA256_ALGORITHM)?;
    let mut digest = [0; 32];
    unsafe { BCryptHash(*provider, None, bytes, &mut digest).ok().ok()? };
    Some(digest)
}

fn authentic(message: &[u8], sig: &[u8; 64]) -> Option<()> {
    let public = hex::<72>(PUBLIC.trim())?;
    let digest = hash(message)?;
    let provider = algorithm(BCRYPT_ECDSA_P256_ALGORITHM)?;
    let mut key = BCRYPT_KEY_HANDLE::default();
    unsafe {
        BCryptImportKeyPair(*provider, None, BCRYPT_ECCPUBLIC_BLOB, &mut key, &public, 0)
            .ok()
            .ok()?;
        let key = Owned::new(key);
        BCryptVerifySignature(*key, None, &digest, sig, BCRYPT_FLAGS(0))
            .ok()
            .ok()
    }
}

fn hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != 2 * N || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = [0; N];
    for (i, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

fn version(s: &str) -> Option<[u32; 3]> {
    let mut parts = s.split('.');
    let mut v = [0; 3];
    for value in &mut v {
        let part = parts.next()?;
        if !part.bytes().all(|n| n.is_ascii_digit()) || (part.len() > 1 && part.starts_with('0')) {
            return None;
        }
        *value = part.parse().ok()?;
    }
    parts.next().is_none().then_some(v)
}

#[derive(Debug, Clone)]
pub(super) struct Release {
    pub version: String,
    pub size: usize,
    pub digest: [u8; 32],
    pub signed: bool,
}

impl Release {
    pub fn parse(data: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(data).ok()?;
        let mut lines = text.lines();
        let body = lines.next()?;
        let sig = hex::<64>(lines.next()?)?;
        if lines.next().is_some() {
            return None;
        }
        authentic(body.as_bytes(), &sig)?;
        Self::fields(body)
    }

    fn fields(body: &str) -> Option<Self> {
        let mut parts = body.split(' ');
        if parts.next()? != "neolinks-windows-x64-v1" {
            return None;
        }
        let number = parts.next()?;
        version(number)?;
        let size = parts.next()?.parse().ok()?;
        if !(1..=64 * 1024 * 1024).contains(&size) {
            return None;
        }
        let digest = hex(parts.next()?)?;
        let signed = match parts.next()? {
            "signed" => true,
            "preview" => false,
            _ => return None,
        };
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            version: number.into(),
            size,
            digest,
            signed,
        })
    }

    pub fn newer(&self, installed: &str) -> Option<bool> {
        Some(version(&self.version)? > version(installed)?)
    }

    pub fn filename(&self) -> String {
        format!("NeoLinks-Windows-Setup-x64-{}.exe", self.version)
    }

    pub fn matches(&self, data: &[u8]) -> bool {
        data.len() == self.size && data.starts_with(b"MZ") && hash(data) == Some(self.digest)
    }
}

// The manifest already identifies the exact file. For signed releases also
// require Windows chain validation, without allowing the provider to show UI.
pub(super) fn signature_status(path: &Path, file: &File) -> i32 {
    let name = HSTRING::from(path.as_os_str());
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(name.as_ptr()),
        hFile: HANDLE(file.as_raw_handle()),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_IGNORE,
        dwProvFlags: WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
        ..Default::default()
    };
    let mut policy = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    unsafe {
        WinVerifyTrust(
            HWND::default(),
            &mut policy,
            (&mut data as *mut WINTRUST_DATA).cast(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const MANIFEST: &[u8] = include_bytes!("../../docs/windows-x64.txt");

    #[test]
    fn accepts_publisher_and_rejects_modified_manifest() {
        let release = Release::parse(MANIFEST).unwrap();
        assert_eq!(release.newer(&release.version), Some(false));
        for index in [0, 25, MANIFEST.len() - 3] {
            let mut changed = MANIFEST.to_vec();
            changed[index] = if changed[index] == b'2' { b'3' } else { b'2' };
            assert!(Release::parse(&changed).is_none());
        }
        assert!(Release::parse(&[MANIFEST, b"extra"].concat()).is_none());
        assert!(Release::parse(&MANIFEST[..42]).is_none());
    }

    #[test]
    fn numeric_order_and_strict_paths() {
        let digest = "ab".repeat(32);
        let make = |v: &str, size: &str| {
            Release::fields(&format!(
                "neolinks-windows-x64-v1 {v} {size} {digest} signed"
            ))
        };
        let r = make("1.10.0", "100").unwrap();
        assert_eq!(r.newer("1.9.99"), Some(true));
        assert_eq!(r.newer("2.0.0"), Some(false));
        assert_eq!(r.newer("1.10.0"), Some(false));
        for v in [
            "0.0",
            "1..0",
            "1.0.3/evil",
            "1.0.0-pre",
            "1.0.01",
            "v2.0.0",
            "0.0.+1",
        ] {
            assert!(make(v, "123").is_none());
        }
        for size in ["-1", "0", "67108865", "x"] {
            assert!(make("2.0.0", size).is_none());
        }
    }

    #[test]
    fn installer_hash_size_and_format_are_all_required() {
        let mut release = Release::parse(MANIFEST).unwrap();
        release.digest = hash(b"MZabc").unwrap();
        release.size = 5;
        assert!(release.matches(b"MZabc"));
        assert!(!release.matches(b"MZabd"));
        assert!(!release.matches(b"MZab"));
        release.digest = hash(b"other").unwrap();
        assert!(!release.matches(b"other"));
    }
}
