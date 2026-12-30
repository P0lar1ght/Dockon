//! 派活时能点名用哪个模型：主模型从名册里看到有哪些可选，`task` 的 `model` 和工作流
//! `agent()` 的 `model` 按 id 点。

use dock_base::config::{load_catalog, ModelChoice, ModelPricing};
use dock_base::usage::USD_TICKS_PER_USD;

/// 能派给 agent 用的：密钥拿得到（走订阅的、本机端点不要密钥的也算），而且不是只给智能
/// 授权做判断的那种。
fn usable() -> Vec<ModelChoice> {
    load_catalog()
        .into_iter()
        .filter(|m| {
            let keyed = m.env_key.is_none() || m.resolved_api_key().is_some();
            !m.decision && (keyed || m.auth_provider().is_some())
        })
        .collect()
}

/// 怎么挑模型：固定的，进系统提示（[`super::roster_view`] 的 `rules`）。有哪些可挑在名册里。
pub(super) const MODEL_RULES: &str = "给子代理（`task` 的 `model`）和工作流（`agent()` 的 `model`）挑模型：跑腿、量大的用便宜的，要紧的判断用强的；被限流（429）时换一个接着做。用户说了用哪个就听用户的。";

/// 名册里「可选模型」那一段。只有一个可用就没得选，不写。
pub(super) fn roster_section() -> Option<String> {
    section_of(&usable())
}

fn section_of(models: &[ModelChoice]) -> Option<String> {
    if models.len() < 2 {
        return None;
    }
    let rows: Vec<String> = models.iter().map(row).collect();
    Some(format!("\n# 可选模型\n{}", rows.join("\n")))
}

fn row(model: &ModelChoice) -> String {
    let mut facts = Vec::new();
    if let Some(window) = model.context_window {
        facts.push(format!("上下文 {}", short(window)));
    }
    if let Some(price) = model.pricing.as_ref().and_then(price_of) {
        facts.push(price);
    }
    if model.supports_images == Some(true) {
        facts.push("能看图".into());
    }
    // 描述常常就是把 id 再写一遍，没有信息量。
    let note = model.description.trim();
    if !note.is_empty() && !note.eq_ignore_ascii_case(&model.id) {
        facts.push(note.chars().take(60).collect());
    }
    if facts.is_empty() {
        format!("- `{}`", model.id)
    } else {
        format!("- `{}`：{}", model.id, facts.join("，"))
    }
}

/// 全是 0 的是包月套餐，按量单价没有意义。
fn price_of(pricing: &ModelPricing) -> Option<String> {
    let per_mtok = |ticks: i64| ticks as f64 / USD_TICKS_PER_USD;
    let (input, output) = (
        per_mtok(pricing.input_ticks_per_mtok),
        per_mtok(pricing.output_ticks_per_mtok),
    );
    (input > 0.0 || output > 0.0)
        .then(|| format!("每百万 token 输入 {input:.2} / 输出 {output:.2}"))
}

fn short(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{}M", tokens / 1_000_000)
    } else {
        format!("{}K", tokens / 1_000)
    }
}

/// 点名的模型能不能用。写错了当场说有哪些，不悄悄换成别的。
pub(crate) fn check(id: &str) -> Result<(), String> {
    let models = usable();
    if models.iter().any(|m| m.id == id) {
        return Ok(());
    }
    let known: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    Err(if load_catalog().iter().any(|m| m.id == id) {
        format!("模型 {id} 没有配密钥，用不了；可用：{}", known.join("、"))
    } else {
        format!("没有 {id} 这个模型；可用：{}", known.join("、"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_roster_lists_what_can_be_picked_and_what_it_costs() {
        let home = tempfile::tempdir().unwrap();
        let _env = dock_base::test_env::scoped()
            .set("DOCK_HOME", home.path())
            .remove("NO_SUCH_KEY");
        let endpoint = "api_base_url = \"http://127.0.0.1:9/v1\"\napi_key = \"k\"";
        let write = |models: &str| std::fs::write(home.path().join("config.toml"), models).unwrap();
        let flash = format!(
            "[model.flash]\n{endpoint}\ndescription = \"flash\"\ncontext_window = 1048576\n\
             [model.flash.pricing]\ninput = 0.28\ncache_read = 0.028\noutput = 0.42\n"
        );
        write(&flash);
        assert_eq!(roster_section(), None, "没得选就不写");

        write(&format!(
            "{flash}[model.plan]\n{endpoint}\ndescription = \"包月，写代码强\"\n\
             [model.plan.pricing]\ninput = 0.0\ncache_read = 0.0\noutput = 0.0\n\
             [model.locked]\napi_base_url = \"http://127.0.0.1:9/v1\"\nenv_key = \"NO_SUCH_KEY\"\n"
        ));
        let text = roster_section().unwrap();
        assert!(
            text.contains("- `flash`：上下文 1M，每百万 token 输入 0.28 / 输出 0.42\n"),
            "{text}"
        );
        assert!(
            text.contains("- `plan`：") && text.contains("包月，写代码强"),
            "{text}"
        );
        assert!(
            !text.contains("locked"),
            "没密钥的列出来只会派了就失败：{text}"
        );

        assert_eq!(check("flash"), Ok(()));
        let locked = check("locked").unwrap_err();
        assert!(
            locked.contains("没有配密钥") && locked.contains("flash、plan"),
            "{locked}"
        );
        assert!(check("flsh").unwrap_err().contains("没有 flsh 这个模型"));
    }
}
