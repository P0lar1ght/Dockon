签名校验的测试样本（`setup/signature.rs`、`setup/upgrade.rs` 的测试用）。

- `dock-t.tar.gz`：只会回 `dock 0.5.0` 的假 dock。
- `dock-t.tar.gz.sha256`：它的 sha256。
- `dock-t.tar.gz.sha256.sig`：用一把**一次性的测试钥匙**对 sha256 文件的签名，绑定版本 0.5.0
  （`tauri signer sign --app-version 0.5.0`）。私钥生成完就删了，不是发版用的那把。
- `test.pub`：那把测试钥匙的公钥（base64，格式同 `tauri.conf.json` 的 `plugins.updater.pubkey`）。
