//! 一次 run 里做完的调用，落盘后续跑直接用。
//!
//! 几条链并着走，谁先谁后每次都可能不同，按序号对不上，所以按内容认：「同样的请求，第几次发」。
//!
//! 只存做成了的。没做成的记一个标记：续跑时它重新跑，而且它跑完之后再起的调用也都重新跑
//! ——它们当初看到的可能是它失败留下的样子（比如没改成的文件）。

use std::collections::HashMap;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::Digest as _;

/// 一条 run 的记录最多这么大。写的时候就拦：写得下、读不回来的话，这条 run 就接不上了。
const MAX_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum SavedError {
    #[error("读写记录出错：{0}")]
    Io(#[from] std::io::Error),
    #[error("记录第 {line} 行坏了：{error}")]
    Parse { line: usize, error: String },
    #[error("这条 run 的记录超过 {limit} 字节上限")]
    Full { limit: u64 },
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Line {
    key: String,
    kind: String,
    /// `None` = 这次没做成，原因在 `error`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    at_ms: u64,
}

#[derive(Default)]
pub struct SavedCalls {
    /// `Some` = 做成了的结果，`None` = 上次没做成。
    calls: HashMap<String, Option<Value>>,
    /// 这次 run 里每种请求发过几次。
    seen: HashMap<String, u32>,
    /// 上次没做成的又跑完了：之后的不再用存下的。
    stale: bool,
    path: Option<PathBuf>,
    bytes: u64,
}

impl SavedCalls {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            ..Self::default()
        }
    }

    /// 读回上次存下的。最后一行没写完（正写着就断电了）丢掉，别的行坏了报错。
    pub fn load(path: PathBuf) -> Result<Self, SavedError> {
        let raw = match read_bounded(&path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        let whole = raw.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
        let mut calls = HashMap::new();
        for (index, line) in raw[..whole].split(|b| *b == b'\n').enumerate() {
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let line: Line = serde_json::from_slice(line).map_err(|e| SavedError::Parse {
                line: index + 1,
                error: e.to_string(),
            })?;
            calls.insert(line.key, line.result);
        }
        if whole < raw.len() {
            std::fs::OpenOptions::new()
                .write(true)
                .open(&path)?
                .set_len(whole as u64)?;
        }
        Ok(Self {
            calls,
            path: Some(path),
            bytes: whole as u64,
            ..Self::default()
        })
    }

    /// 存下了几个做成的调用。
    pub fn len(&self) -> usize {
        self.calls.values().flatten().count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 这次请求的身份，以及能不能直接用存下的结果。发起调用时按先后各调一次。
    pub fn begin(&mut self, kind: &str, payload: &Value) -> (String, Option<Value>) {
        let hash = request_hash(kind, payload);
        let nth = self.seen.entry(hash.clone()).or_default();
        *nth += 1;
        let key = format!("{hash}#{nth}");
        let saved = (!self.stale)
            .then(|| self.calls.get(&key).cloned().flatten())
            .flatten();
        (key, saved)
    }

    /// 真跑完了一次。`Err` 是没做成的原因。
    pub fn finish(
        &mut self,
        key: String,
        kind: &str,
        outcome: Result<Value, String>,
    ) -> Result<(), SavedError> {
        let (result, error) = match outcome {
            Ok(result) => (Some(result), None),
            Err(error) => (None, Some(error)),
        };
        if matches!(self.calls.get(&key), Some(None)) {
            self.stale = true;
        }
        let mut line = serde_json::to_string(&Line {
            key: key.clone(),
            kind: kind.to_string(),
            result: result.clone(),
            error,
            at_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
        })
        .map_err(|e| SavedError::Io(std::io::Error::other(e)))?;
        line.push('\n');
        if self.bytes.saturating_add(line.len() as u64) > MAX_BYTES {
            return Err(SavedError::Full { limit: MAX_BYTES });
        }
        if let Some(path) = &self.path {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?;
            file.write_all(line.as_bytes())?;
            file.sync_data()?;
        }
        self.bytes += line.len() as u64;
        self.calls.insert(key, result);
        Ok(())
    }
}

/// 只读普通文件，不跟符号链接，也不读超过上限的。
fn read_bounded(path: &Path) -> std::io::Result<Vec<u8>> {
    let refuse = |why: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, why.to_string());
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(refuse("不是普通文件"));
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut content = Vec::new();
    options
        .open(path)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut content)?;
    if content.len() as u64 > MAX_BYTES {
        return Err(refuse("超过大小上限"));
    }
    Ok(content)
}

/// 一次请求的指纹。键的先后不影响。
fn request_hash(kind: &str, payload: &Value) -> String {
    let mut hasher = sha2::Sha256::new();
    hasher.update(kind.as_bytes());
    hasher.update([0u8]);
    hasher.update(canonical(payload).to_string().as_bytes());
    let digest = hasher.finalize();
    digest.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_unstable_by_key(|(key, _)| *key);
            let entries = entries.into_iter();
            Value::Object(entries.map(|(k, v)| (k.clone(), canonical(v))).collect())
        }
        Value::Array(items) => items.iter().map(canonical).collect(),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(saved: &mut SavedCalls, prompt: &str) -> (String, Option<Value>) {
        saved.begin("spawn_agent", &json!({ "prompt": prompt }))
    }

    #[test]
    fn a_saved_call_is_found_by_content_whatever_the_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("calls.jsonl");
        let mut first = SavedCalls::new(Some(path.clone()));
        let (a, _) = call(&mut first, "a");
        let (b, _) = call(&mut first, "b");
        // b 先做完。
        first.finish(b, "spawn_agent", Ok(json!("B"))).unwrap();
        first.finish(a, "spawn_agent", Ok(json!("A"))).unwrap();

        let mut again = SavedCalls::load(path).unwrap();
        assert_eq!(again.len(), 2);
        assert_eq!(call(&mut again, "b").1, Some(json!("B")));
        assert_eq!(call(&mut again, "a").1, Some(json!("A")));
        assert_eq!(
            call(&mut again, "a").1,
            None,
            "同样的话第二次说是另一次调用"
        );
    }

    #[test]
    fn what_ran_after_a_failure_runs_again_once_the_failure_is_retried() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("calls.jsonl");
        let mut first = SavedCalls::new(Some(path.clone()));
        let (sibling, _) = call(&mut first, "sibling");
        first
            .finish(sibling, "spawn_agent", Ok(json!("ok")))
            .unwrap();
        let (broken, _) = call(&mut first, "broken");
        first
            .finish(broken, "spawn_agent", Err("限流".into()))
            .unwrap();
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(on_disk.contains("限流"), "没做成的原因也要留下：{on_disk}");
        let (after, _) = call(&mut first, "after");
        first
            .finish(after, "spawn_agent", Ok(json!("built on a failure")))
            .unwrap();

        let mut again = SavedCalls::load(path).unwrap();
        assert_eq!(call(&mut again, "sibling").1, Some(json!("ok")));
        let (broken, saved) = call(&mut again, "broken");
        assert_eq!(saved, None, "没做成的要重跑");
        again
            .finish(broken, "spawn_agent", Ok(json!("fixed")))
            .unwrap();
        assert_eq!(call(&mut again, "after").1, None, "它看到的是失败时的样子");
    }

    #[test]
    fn a_torn_last_line_is_dropped_and_appending_still_works() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("calls.jsonl");
        let mut first = SavedCalls::new(Some(path.clone()));
        let (a, _) = call(&mut first, "a");
        first.finish(a, "spawn_agent", Ok(json!("A"))).unwrap();
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(b"{\"key\":\"half").unwrap();
        drop(file);

        let mut again = SavedCalls::load(path.clone()).unwrap();
        let (b, _) = call(&mut again, "b");
        again.finish(b, "spawn_agent", Ok(json!("B"))).unwrap();
        assert_eq!(SavedCalls::load(path).unwrap().len(), 2);
    }

    #[test]
    fn a_broken_line_in_the_middle_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("calls.jsonl");
        std::fs::write(&path, "not json\n").unwrap();
        assert!(matches!(
            SavedCalls::load(path),
            Err(SavedError::Parse { line: 1, .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_or_an_oversized_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.jsonl");
        std::fs::write(&real, "").unwrap();
        let link = dir.path().join("calls.jsonl");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(matches!(SavedCalls::load(link), Err(SavedError::Io(_))));
        std::fs::File::options()
            .write(true)
            .open(&real)
            .unwrap()
            .set_len(MAX_BYTES + 1)
            .unwrap();
        assert!(matches!(SavedCalls::load(real), Err(SavedError::Io(_))));
    }

    #[test]
    fn a_record_never_grows_past_what_can_be_read_back() {
        let mut saved = SavedCalls::new(None);
        saved.bytes = MAX_BYTES - 10;
        let (key, _) = call(&mut saved, "a");
        assert!(matches!(
            saved.finish(key, "spawn_agent", Ok(json!("A"))),
            Err(SavedError::Full { .. })
        ));
    }

    #[test]
    fn the_same_request_has_the_same_fingerprint_whatever_the_key_order() {
        let one = serde_json::from_str(r#"{"a":1,"b":{"c":2,"d":3}}"#).unwrap();
        let two = serde_json::from_str(r#"{"b":{"d":3,"c":2},"a":1}"#).unwrap();
        assert_eq!(request_hash("k", &one), request_hash("k", &two));
        assert_ne!(request_hash("k", &one), request_hash("other", &one));
    }
}
