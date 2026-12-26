//! AI 下载规则调用的独立命令。不创建主数据库，不启动桌面窗口或管理端口。
use serde_json::json;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let args = std::env::args_os()
        .skip(1)
        .map(|v| v.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    let structured = args.iter().any(|v| v == "--json");
    let output = match phuket_switch::download::run(args).await {
        Ok(value) => value,
        Err(e) => json!({"ok":false,"error":phuket_switch::redact(&e.message),"code":e.code}),
    };
    let success = output["ok"] == true;
    if structured {
        println!("{output}");
    } else if let Some(help) = output["help"].as_str() {
        println!("{help}");
    } else if let Some(path) = output["path"].as_str() {
        println!("下载已完成：{path}");
    } else if let Some(e) = output["error"].as_str() {
        eprintln!("下载失败：{e}");
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&output).unwrap_or_default()
        );
    }
    if !success {
        std::process::exit(1);
    }
}
