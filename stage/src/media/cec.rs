use serde_json::Value;

pub async fn hdmi_cec_power(on: bool) -> Result<Value, String> {
    #[cfg(target_os = "linux")]
    if std::path::Path::new("/dev/cec0").exists() {
        let flag = if on { "--image-view-on" } else { "--standby" };
        let status = tokio::process::Command::new("cec-ctl")
            .args(["-d", "/dev/cec0", "--to", "0", flag])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .map_err(|e| format!("cec-ctl failed: {e}"))?;
        return Ok(serde_json::json!({
            "ok": status.success(),
            "power": if on { "on" } else { "off" },
            "cec": status.success()
        }));
    }
    let _ = on;
    Err("CEC device /dev/cec0 not available".into())
}
