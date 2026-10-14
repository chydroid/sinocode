use std::panic::{catch_unwind, AssertUnwindSafe};

fn main() {
    // Rust 1.96.0 在 Windows 上有 std::process::Command::output() 的竞态 bug：
    // embed-resource → rustc_version::version() → Command::output() 创建管道时
    // 可能 panic（Os { code: 0, "操作成功完成" }）。
    // 该竞态是间歇性的，重试即可成功。
    if catch_unwind(AssertUnwindSafe(tauri_build::build)).is_err() {
        tauri_build::build()
    }

    // tauri-build 的 Windows 资源（含 Common-Controls v6 清单）默认只链给 bin 目标；
    // 补一条全目标链接参数，让测试/示例目标（#[test] 单元测试、e2e_test）也带上清单，
    // 否则 rfd 的 TaskDialogIndirect 在 comctl32 v5 下加载失败，启动即弹"无法定位程序输入点"。
    // 注意：该参数使 bin 目标重复链接同一资源（tauri 已按 -bins 链过一次），
    // 链接日志会多出 duplicate leaf (ICON/VERSION) 警告，属预期，勿因噪音删掉本条。
    let res = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("libresource.a");
    if res.exists() {
        println!("cargo:rustc-link-arg={}", res.display());
    }
}
