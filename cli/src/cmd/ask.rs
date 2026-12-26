use crate::cli::{extract_url_flags, split_json_and_terms, CliClient};
use serde_json::{json, Value};

const ASK_USAGE: &str = "\
Usage:
  mayphus ask [--json] [--url URL] <task...>";

fn parse_ask_args(args: &[String]) -> Result<(String, Option<String>, bool), String> {
    let (rest, url) = extract_url_flags(args, ASK_USAGE)?;
    let (terms, json_mode) = split_json_and_terms(&rest, ASK_USAGE)?;
    let task = terms.join(" ").trim().to_string();
    if task.is_empty() {
        return Err(format!("missing task\n{ASK_USAGE}"));
    }
    Ok((task, url, json_mode))
}

pub async fn run_ask_cli(args: &[String]) -> Result<(), String> {
    let (task, url, json_mode) = parse_ask_args(args)?;
    let cli = CliClient::resolve(url.as_deref(), 35)?;
    let payload = json!({ "task": task });
    let body = cli.post_json("/api/agent", Some(&payload)).await?;
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&body).unwrap_or_default());
    } else if let Some(reply) = body.get("reply").and_then(Value::as_str) {
        println!("{reply}");
    } else if let Some(err) = body.get("error").and_then(Value::as_str) {
        return Err(err.to_string());
    } else {
        println!("{body}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| v.to_string()).collect()
    }

    #[test]
    fn parses_ask_cli_args() {
        assert_eq!(
            parse_ask_args(&s(&["what", "is", "the", "weather"])).unwrap(),
            ("what is the weather".into(), None, false)
        );
        assert_eq!(
            parse_ask_args(&s(&["--json", "--url", "http://pb62:9123", "list", "memories"]))
                .unwrap(),
            ("list memories".into(), Some("http://pb62:9123".into()), true)
        );
        assert!(parse_ask_args(&s(&[])).is_err());
    }
}
