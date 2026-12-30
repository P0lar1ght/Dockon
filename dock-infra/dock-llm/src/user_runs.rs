//! 连着的几条 `user` 消息合成一条。
//!
//! 会话里一条提醒、一句用户的话各是一条事件，照着发就是一串连续的 `user`。有的模型要求
//! `user` / `assistant` 交替（自己部署的居多），见到连续两条直接报错；Anthropic 会自动合，但那是
//! 它的好意。会话记录不动，只在请求拼好之后合：两次模型回复之间的内容固定不变，所以已经发出去的
//! 那几条不会因为后面多了消息而变样，前缀缓存照样接得上。

use serde_json::{json, Value};

/// 合并后的 `content` 长什么样。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Join {
    /// 一段一个内容块（Messages）：缓存断点打在块上，得留着边界。
    Blocks,
    /// 全是文字就拼成一个字符串，空一行隔开；带图片才分块，文字块的 `type` 用给的这个。
    /// chat 和 Responses 用：有的兼容端点文字只认字符串。
    Text(&'static str),
}

/// 把 `messages` 里连着的 `user` 合成一条，别的原样、顺序不变。单独一条的不动。
pub(crate) fn merge(messages: Vec<Value>, join: Join) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(messages.len());
    for mut message in messages {
        match out.last_mut() {
            Some(last) if is_user(last) && is_user(&message) => {
                let (a, b) = (last["content"].take(), message["content"].take());
                last["content"] = join_content(a, b, join);
            }
            _ => out.push(message),
        }
    }
    out
}

fn is_user(message: &Value) -> bool {
    message["role"] == "user"
}

fn join_content(a: Value, b: Value, join: Join) -> Value {
    let kind = match join {
        Join::Blocks => "text",
        Join::Text(kind) => kind,
    };
    if let (Join::Text(_), Value::String(a), Value::String(b)) = (join, &a, &b) {
        let texts = [a.as_str(), b.as_str()];
        let said: Vec<&str> = texts.into_iter().filter(|t| !t.trim().is_empty()).collect();
        return json!(said.join("\n\n"));
    }
    let mut blocks = into_blocks(a, kind);
    blocks.extend(into_blocks(b, kind));
    Value::Array(blocks)
}

/// 空文字不成块：Anthropic 不收空的文字块。
fn into_blocks(content: Value, kind: &str) -> Vec<Value> {
    match content {
        Value::Array(blocks) => blocks,
        Value::String(text) if !text.trim().is_empty() => {
            vec![json!({ "type": kind, "text": text })]
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(content: Value) -> Value {
        json!({ "role": "user", "content": content })
    }

    #[test]
    fn text_runs_become_one_string_and_everything_else_stays_put() {
        let sent = vec![
            json!({ "role": "system", "content": "s" }),
            user(json!("规约")),
            user(json!("你好")),
            user(json!(" ")),
            user(json!("今天")),
            json!({ "role": "assistant", "content": "在" }),
            user(json!("单独一条")),
        ];
        assert_eq!(
            merge(sent, Join::Text("text")),
            [
                json!({ "role": "system", "content": "s" }),
                user(json!("规约\n\n你好\n\n今天")),
                json!({ "role": "assistant", "content": "在" }),
                user(json!("单独一条")),
            ]
        );
    }

    /// 图片夹在中间：前后的文字各成一块，先后不变。
    #[test]
    fn an_image_keeps_its_place_between_the_texts() {
        let image = json!({ "type": "input_image", "image_url": "data:x" });
        let asked = json!([{ "type": "input_text", "text": "看图" }, image]);
        let got = merge(
            vec![user(json!("规约")), user(asked), user(json!("今天"))],
            Join::Text("input_text"),
        );
        assert_eq!(
            got,
            [user(json!([
                { "type": "input_text", "text": "规约" },
                { "type": "input_text", "text": "看图" },
                image,
                { "type": "input_text", "text": "今天" },
            ]))]
        );
    }

    /// Messages：工具结果必须排在这条 `user` 的最前面，后面跟着的提醒接在它后面。
    #[test]
    fn blocks_keep_tool_results_first() {
        let result = json!({ "type": "tool_result", "tool_use_id": "c1", "content": "ok" });
        let got = merge(
            vec![
                user(json!([result])),
                user(json!("提醒")),
                user(json!("再问")),
            ],
            Join::Blocks,
        );
        assert_eq!(
            got,
            [user(json!([
                result,
                { "type": "text", "text": "提醒" },
                { "type": "text", "text": "再问" },
            ]))]
        );
    }
}
