//! Slice 9 updater: the same `latest.json` and minisign key as the Tauri app (app/src-tauri/tauri.conf.json).
//! Checked in the background at start; a verified installer runs silently when the app quits,
//! so an update never cuts a stream.
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;

use base64::{engine::general_purpose::STANDARD, Engine};

pub const ENDPOINT: &str = "https://github.com/yagoriccomi/stream-p2p/releases/latest/download/latest.json";
pub const PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDhDMDg4NjU0MUY0RkVBNjcKUldSbjZrOGZWSVlJakRxMWtoQkpjMXFQdmVocFhGT2NrRnZjMHJGUytQWllaNExMcVJEbERINTIK";
// ponytail: own entry in the same latest.json. Today's "windows-x86_64" is the Tauri installer and
// must not replace this app; slice 12 publishes this key (or points the native app at the old one).
const PLATFORM: &str = "windows-x86_64-native";
const NO_WINDOW: u32 = 0x0800_0000;

static PENDING: Mutex<Option<PathBuf>> = Mutex::new(None);

#[derive(Debug, PartialEq)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub signature: String,
}

pub fn parse(json: &str) -> Option<Release> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let p = &v["platforms"][PLATFORM];
    Some(Release { version: v["version"].as_str()?.into(), url: p["url"].as_str()?.into(), signature: p["signature"].as_str()?.into() })
}

// "v1.2.3" or "1.2.3-beta": only major.minor.patch count.
fn triple(v: &str) -> Option<(u64, u64, u64)> {
    let mut it = v.trim().trim_start_matches('v').split(['-', '+']).next()?.split('.').map(|n| n.parse().ok());
    Some((it.next()??, it.next().unwrap_or(Some(0))?, it.next().unwrap_or(Some(0))?))
}

pub fn newer(current: &str, latest: &str) -> bool {
    matches!((triple(current), triple(latest)), (Some(c), Some(l)) if l > c)
}

/// Both arguments are base64 of the whole minisign file, as Tauri stores them.
pub fn verify(pubkey_b64: &str, sig_b64: &str, data: &[u8]) -> Result<(), String> {
    let text = |b: &str| STANDARD.decode(b.trim()).ok().and_then(|d| String::from_utf8(d).ok()).ok_or("base64 inválido");
    let pk = minisign_verify::PublicKey::decode(&text(pubkey_b64)?).map_err(|e| e.to_string())?;
    let sig = minisign_verify::Signature::decode(&text(sig_b64)?).map_err(|e| e.to_string())?;
    pk.verify(data, &sig, false).map_err(|e| e.to_string())
}

// ponytail: Windows' own curl.exe (10 1803+) follows GitHub's redirects with no HTTP crate; swap for
// an HTTP client if a progress bar is ever wanted.
fn get(url: &str, to: &PathBuf) -> Result<(), String> {
    let ok = Command::new("curl.exe").args(["-fsSL", "--max-time", "600", "-o"]).arg(to).arg(url).creation_flags(NO_WINDOW).status().map_err(|e| e.to_string())?.success();
    if ok { Ok(()) } else { Err(format!("download falhou: {url}")) }
}

fn check() -> Result<(), String> {
    let dir = std::env::temp_dir().join("stream-p2p-update");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let json = dir.join("latest.json");
    get(&std::env::var("SP2P_UPDATE_URL").unwrap_or_else(|_| ENDPOINT.into()), &json)?;
    let Some(r) = parse(&std::fs::read_to_string(&json).map_err(|e| e.to_string())?) else { return Ok(()) };
    if !newer(env!("CARGO_PKG_VERSION"), &r.version) {
        return Ok(());
    }
    let setup = dir.join(format!("stream-p2p-{}-setup.exe", r.version.trim_start_matches('v')));
    get(&r.url, &setup)?;
    verify(PUBKEY, &r.signature, &std::fs::read(&setup).map_err(|e| e.to_string())?).map_err(|e| {
        let _ = std::fs::remove_file(&setup);
        format!("assinatura inválida: {e}")
    })?;
    eprintln!("atualização: {} baixada e verificada; instala ao sair", r.version);
    *PENDING.lock().unwrap() = Some(setup);
    Ok(())
}

/// Only installed copies (next to the NSIS uninstaller) update; a dev build never does.
pub fn spawn_check() {
    let installed = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join("uninstall.exe").exists())).unwrap_or(false);
    if installed {
        std::thread::spawn(|| {
            if let Err(e) = check() {
                eprintln!("atualização: {e}");
            }
        });
    }
}

/// At quit: the installer first asks this exe to quit (`--quit`), then replaces it.
pub fn install_pending() {
    if let Some(setup) = PENDING.lock().unwrap().take() {
        let _ = Command::new(setup).arg("/S").spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Throwaway key made for this test only (its secret half was never saved). Signs b"stream-p2p test installer".
    const TEST_PUB: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IFRFU1QKUldTM1liWUtaUXZjWjVDWmQvSitFS1lNZk1uMWpZc0dkSEVTSUIzNXJZTXpPa3RVUE0rSHhoNnkK";
    const TEST_SIG: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRlc3Qga2V5ClJVUzNZYllLWlF2Y1owb09HdWJsVUQzSXNOY2s3UHJhR0k2VVVDblFBdjRROWlQZ2RBbEpmQW8reXVtck9oYm1HTFhsKzJLT0p5dHRIcmRnOW84R0xCS3BjL1ZDa2ZFVXRBND0KdHJ1c3RlZCBjb21tZW50OiB0aW1lc3RhbXA6MAlmaWxlOnNldHVwLmV4ZQpma0VNSWRPRmkvR1JoWVRkNlVGRzFDYjh1NEo3b2krREFqZnhhUmsvaitDenNLRFBaaHhoTkpZbUZ3cTJ1SFBBWUNHRUdJNDNBTzVBL1RnOXJPRjlEZz09Cg==";

    #[test]
    fn minisign_accepts_only_the_signed_bytes_and_key() {
        assert_eq!(verify(TEST_PUB, TEST_SIG, b"stream-p2p test installer"), Ok(()));
        assert!(verify(TEST_PUB, TEST_SIG, b"stream-p2p test installer!").is_err());
        assert!(verify(PUBKEY, TEST_SIG, b"stream-p2p test installer").is_err(), "real key rejects the test signature");
        assert!(verify(TEST_PUB, "não é base64", b"").is_err());
    }

    #[test]
    fn the_real_pubkey_decodes() {
        let text = String::from_utf8(STANDARD.decode(PUBKEY).unwrap()).unwrap();
        assert!(minisign_verify::PublicKey::decode(&text).is_ok());
    }

    #[test]
    fn latest_json_reads_the_native_entry_only() {
        let tauri_only = r#"{"version":"0.2.4","platforms":{"windows-x86_64":{"signature":"s","url":"https://x/tauri.exe"}}}"#;
        assert_eq!(parse(tauri_only), None);
        let both = r#"{"version":"v0.3.0","notes":"","pub_date":"2026-11-13T00:00:00Z","platforms":{
            "windows-x86_64":{"signature":"s","url":"https://x/tauri.exe"},
            "windows-x86_64-native":{"signature":"n","url":"https://x/native-setup.exe"}}}"#;
        assert_eq!(parse(both), Some(Release { version: "v0.3.0".into(), url: "https://x/native-setup.exe".into(), signature: "n".into() }));
        assert_eq!(parse("not json"), None);
    }

    #[test]
    fn version_compare() {
        assert!(newer("0.1.0", "0.2.0"));
        assert!(newer("0.2.3", "v0.2.10"));
        assert!(newer("0.9.9", "1.0"));
        assert!(!newer("0.2.3", "0.2.3"));
        assert!(!newer("0.2.3", "0.2.3-beta"));
        assert!(!newer("1.0.0", "0.9.9"));
        assert!(!newer("0.1.0", "lixo"));
    }
}
