// 阻止 Windows 释放控制台窗口
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // 尝试加载 .env 文件，让用户可在项目目录放置 .env 来配置环境变量
    // 搜索路径：当前目录 → 用户主目录下 .cncoder/.env
    let _ = dotenvy::dotenv();
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_default();
    let _ = dotenvy::from_filename_override(
        std::path::Path::new(&home).join(".cncoder").join(".env"),
    );
    cncoder_gui_lib::run()
}
