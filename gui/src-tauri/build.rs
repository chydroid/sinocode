use std::env;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;

fn is_windows_msvc() -> bool {
    env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
}

fn run_tauri_build() {
    if is_windows_msvc() {
        // MSVC 下由本脚本把 Common-Controls v6 清单链进所有目标（见 main），
        // 这里让 tauri-build 不再把 RT_MANIFEST 编进资源——否则 bin 目标会同时
        // 拿到 tauri 的 `-bins` 资源和本脚本的全目标链接参数，两份 RT_MANIFEST
        // 会让 link.exe 报 LNK1123（duplicate resource）。
        tauri_build::try_build(
            tauri_build::Attributes::new()
                .windows_attributes(tauri_build::WindowsAttributes::new_without_app_manifest()),
        )
        .expect("tauri-build failed");
    } else {
        tauri_build::build();
    }
}

fn main() {
    // Rust 1.96.0 在 Windows 上有 std::process::Command::output() 的竞态 bug：
    // embed-resource → rustc_version::version() → Command::output() 创建管道时
    // 可能 panic（Os { code: 0, "操作成功完成" }）。
    // 该竞态是间歇性的，重试即可成功。
    if catch_unwind(AssertUnwindSafe(run_tauri_build)).is_err() {
        run_tauri_build();
    }

    // tauri-build 的 Windows 资源（含 Common-Controls v6 清单）默认只链给 bin 目标
    // （embed-resource 的 `compile()` 只发 `cargo:rustc-link-arg-bins`），lib 单元
    // 测试（`cargo test --lib` 生成的 sinocode_gui_lib-*.exe）与 example 目标不链，
    // rfd 的 TaskDialogIndirect 在 comctl32 v5 下解析不到，进程启动即
    // 0xc0000139 STATUS_ENTRYPOINT_NOT_FOUND。`rustc-link-arg-tests` 只覆盖
    // integration-test 目标，不覆盖 lib 单元测试（本包没有独立 tests/ 目标时
    // cargo 还会直接报 "does not have a test target"），所以只能发全目标参数。
    if is_windows_msvc() {
        // 清单内容与 tauri-build 2.7.4 的 src/windows-app-manifest.xml 相同；
        // 升级 tauri-build 时须同步本文件。
        let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("app.manifest");
        println!("cargo:rerun-if-changed={}", manifest.display());
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTINPUT:{}", manifest.display());
    } else {
        // GNU(windres) 编译出 `OUT_DIR/libresource.a`（含清单）。同样用全目标参数；
        // bin 会重复链接同一资源，链接日志出现 duplicate leaf (ICON/VERSION) 警告，
        // 属预期，勿因噪音删掉本条。资源产物名在 MSVC 下是 resource.lib，但那条
        // 分支走上面的 /MANIFESTINPUT，不再重复链资源。
        let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
        let res = out_dir.join("libresource.a");
        if res.exists() {
            println!("cargo:rustc-link-arg={}", res.display());
        }
    }
}
