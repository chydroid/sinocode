use std::panic::{catch_unwind, AssertUnwindSafe};

fn main() {
    // Rust 1.96.0 在 Windows 上有 std::process::Command::output() 的竞态 bug：
    // embed-resource → rustc_version::version() → Command::output() 创建管道时
    // 可能 panic（Os { code: 0, "操作成功完成" }）。
    // 该竞态是间歇性的，重试即可成功。
    if catch_unwind(AssertUnwindSafe(tauri_build::build)).is_err() {
        tauri_build::build()
    }
}
