// =============================================================================
// 集成测试 - 测试辅助工具
// =============================================================================
// 提供集成测试共用的辅助函数和 fixture，避免重复代码。
// 注意：Rust 集成测试中，common 模块不会自动被识别为测试模块，
// 需要通过 mod 引入。
// =============================================================================

pub mod fixtures {
    use std::path::PathBuf;

    /// 创建临时项目目录，包含基本的 Rust 项目结构
    ///
    /// 返回 `tempfile::TempDir`，当它被 drop 时会自动清理临时目录。
    pub fn create_test_project() -> tempfile::TempDir {
        let tmp = tempfile::TempDir::new().unwrap();
        // 创建基本项目结构
        std::fs::write(tmp.path().join("main.rs"), "fn main() {}").unwrap();
        std::fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname = \"test\"\nversion = \"0.1.0\"",
        )
        .unwrap();
        std::fs::create_dir(tmp.path().join("src")).ok();
        std::fs::write(tmp.path().join("src/lib.rs"), "").unwrap();
        tmp
    }

    /// 创建临时目录并返回其路径
    pub fn create_temp_dir() -> tempfile::TempDir {
        tempfile::TempDir::new().unwrap()
    }

    /// 在指定目录下创建 .sinocode 配置目录
    pub fn create_config_dir(parent: &std::path::Path) -> PathBuf {
        let config_dir = parent.join(".sinocode");
        std::fs::create_dir_all(&config_dir).unwrap();
        config_dir
    }
}
