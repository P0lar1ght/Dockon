//! 终端版安装包的签名校验。
//!
//! sha256 和安装包放在同一个 Release 上，只能防下载损坏，防不了 Release 被人换掉。
//! 所以发版时再用桌面 App 自动升级的同一把 minisign 钥匙（`~/.tauri/dock-updater.key`，
//! 只在维护者本机）给每个 `dock-<target>.tar.gz.sha256` 签名，绑定版本号
//! （`tauri signer sign --app-version`，由 `dock-gui/scripts/bundle-dock.mjs` 做），
//! 传成 `….sha256.sig`。`dock upgrade` 和后台自动升级装之前先验签，公钥编在二进制里。
//!
//! - 从 [`FIRST_SIGNED`] 起的版本必须有签名；更早的版本发布时还没有这一步，照旧只比 sha256
//!   （撤回时可能要退回到它们）。
//! - 签名里绑定的版本必须就是要装的版本：拿旧版的合法签名冒充新版装不上（同 App 的
//!   `requireSignedVersion`）。

use base64::Engine;
use minisign_verify::{PublicKey, Signature};
use semver::Version;

/// 发版用的公钥，和 `dock-gui/src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey` 是同一把
/// （有测试对着）。换钥匙两边一起换，已经装上的旧版会拒绝新钥匙签的包。
pub(crate) const RELEASE_PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDg5OEM2MDM4NDIzM0YyNzQKUldSMDhqTkNPR0NNaVVDeTU5Q3B3eVhVUVQwSWh6czZzRnUyU0MxSm1PRUhUVFlnNXozMzd6WDMK";

/// 第一个发布时带签名的版本。
pub(crate) const FIRST_SIGNED: &str = "0.4.2";

/// 用哪把公钥验；`None` = 不验（只在单元测试里：测试没设 `DOCK_UPGRADE_PUBKEY` 时
/// 假 Release 没有签名）。发布的二进制永远是 [`RELEASE_PUBKEY`]，没有开关能关。
pub(crate) fn release_pubkey() -> Option<String> {
    #[cfg(test)]
    {
        std::env::var("DOCK_UPGRADE_PUBKEY").ok()
    }
    #[cfg(not(test))]
    {
        Some(RELEASE_PUBKEY.to_string())
    }
}

/// 这个版本要不要签名（`v` 前缀可有可无）。解析不了按要算：不猜。
pub(crate) fn requires_signature(version: &str) -> bool {
    let first = Version::parse(FIRST_SIGNED).expect("FIRST_SIGNED 是合法版本");
    Version::parse(version.trim_start_matches('v'))
        .map(|v| v.cmp_precedence(&first).is_ge())
        .unwrap_or(true)
}

fn decode_b64(what: &str, text: &str) -> Result<String, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .map_err(|e| format!("{what}不是合法的 base64：{e}"))?;
    String::from_utf8(bytes).map_err(|_| format!("{what}不是文本"))
}

/// 验 `data`（sha256 文件的原文）的签名 `sig_b64`（`.sig` 文件内容），签名必须绑定 `version`。
pub(crate) fn verify(
    data: &[u8],
    sig_b64: &str,
    version: &str,
    pubkey_b64: &str,
) -> Result<(), String> {
    let pubkey = PublicKey::decode(&decode_b64("公钥", pubkey_b64)?)
        .map_err(|e| format!("公钥无法解析：{e}"))?;
    let sig = Signature::decode(&decode_b64("签名", sig_b64)?)
        .map_err(|e| format!("签名无法解析：{e}"))?;
    pubkey
        .verify(data, &sig, true)
        .map_err(|_| "签名对不上：安装包不是 Dock 发布的，或者被改过".to_string())?;
    // 验过之后 trusted comment 才可信（它也在签名范围里）。
    let want = version.trim_start_matches('v');
    let signed = sig
        .trusted_comment()
        .split('\t')
        .find_map(|kv| kv.strip_prefix("version:"));
    match signed {
        Some(v) if v == want => Ok(()),
        Some(v) => Err(format!("签名是给 v{v} 的，不是 v{want}：拒绝安装")),
        None => Err(format!("签名里没写版本，无法确认是 v{want} 的包")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/signed-release")
            .join(name)
    }

    fn read(name: &str) -> String {
        std::fs::read_to_string(fixture(name)).unwrap()
    }

    #[test]
    fn release_key_is_the_one_the_desktop_app_trusts() {
        let conf: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../dock-gui/src-tauri/tauri.conf.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(conf["plugins"]["updater"]["pubkey"], RELEASE_PUBKEY);
        // 解得开，是一把真的 minisign 公钥。
        PublicKey::decode(&decode_b64("公钥", RELEASE_PUBKEY).unwrap()).unwrap();
    }

    #[test]
    fn a_good_signature_for_this_version_passes() {
        let data = read("dock-t.tar.gz.sha256");
        verify(
            data.as_bytes(),
            &read("dock-t.tar.gz.sha256.sig"),
            "v0.5.0",
            &read("test.pub"),
        )
        .unwrap();
    }

    #[test]
    fn tampered_data_other_versions_and_other_keys_are_refused() {
        let data = read("dock-t.tar.gz.sha256");
        let sig = read("dock-t.tar.gz.sha256.sig");
        let key = read("test.pub");
        let tampered = data.replacen('f', "0", 1);
        assert!(verify(tampered.as_bytes(), &sig, "0.5.0", &key)
            .unwrap_err()
            .contains("签名对不上"));
        // 合法签名，但签的是 0.5.0：不能拿来装 0.6.0。
        assert!(verify(data.as_bytes(), &sig, "0.6.0", &key)
            .unwrap_err()
            .contains("v0.5.0"));
        // 发版钥匙验测试钥匙签的：对不上。
        assert!(verify(data.as_bytes(), &sig, "0.5.0", RELEASE_PUBKEY)
            .unwrap_err()
            .contains("签名对不上"));
        assert!(verify(data.as_bytes(), "乱码", "0.5.0", &key).is_err());
    }

    #[test]
    fn versions_before_signing_started_do_not_need_one() {
        assert!(!requires_signature("0.4.1"));
        assert!(!requires_signature("v0.4.0"));
        assert!(!requires_signature("0.4.2-rc.1"));
        assert!(requires_signature("0.4.2"));
        assert!(requires_signature("v1.0.0"));
        assert!(requires_signature("不是版本"));
    }
}
