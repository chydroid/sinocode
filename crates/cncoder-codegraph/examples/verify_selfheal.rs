//! 一次性验证 open_self_healing 能自愈损坏的 db。用后即删。
use cncoder_codegraph::facade::CodeGraph;
use rusqlite::Connection;
use std::path::PathBuf;

fn main() {
    let root = PathBuf::from(std::env::var("CG_ROOT").unwrap_or_else(|_| ".".into()));
    let mode = std::env::var("CG_MODE").unwrap_or_else(|_| "selfheal".into());

    match mode.as_str() {
        "healthy" => {
            let cg = CodeGraph::open(&root).expect("open");
            println!("is_healthy = {}", cg.is_healthy());
        }
        "checkpoint" => {
            // 重建（自愈）后再强制 WAL checkpoint，验证 FTS 是否恢复
            let cg = CodeGraph::open_self_healing(&root).expect("self_healing");
            drop(cg);
            let db = root.join(".codegraph/codegraph.db");
            let mut conn = Connection::open(&db).expect("open conn");
            let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
            println!("checkpoint done");
            let cg2 = CodeGraph::open(&root).expect("open2");
            match cg2.search("MonitorController", &Default::default()) {
                Ok(r) => println!("search after checkpoint OK: {} results", r.len()),
                Err(e) => println!("search after checkpoint ERROR: {:?}", e),
            }
        }
        "fresh" => {
            // 全新目录 init + index_all，验证干净环境 FTS 是否正常
            let fresh = std::env::temp_dir().join("cg_fresh_test");
            let _ = std::fs::remove_dir_all(&fresh);
            std::fs::create_dir_all(&fresh).expect("mkdir");
            std::fs::write(
                fresh.join("main.py"),
                "class MonitorController:\n    def index(self): pass\n",
            )
            .expect("write");
            let cg = cncoder_codegraph::CodeGraph::init(&fresh).expect("init");
            cg.index_all::<fn(&cncoder_codegraph::IndexProgress)>(None)
                .expect("index_all");
            drop(cg);
            let cg2 = cncoder_codegraph::CodeGraph::open(&fresh).expect("open");
            println!("fresh is_healthy = {}", cg2.is_healthy());
            match cg2.search("MonitorController", &Default::default()) {
                Ok(r) => println!("fresh search OK: {} results", r.len()),
                Err(e) => println!("fresh search ERROR: {:?}", e),
            }
        }
        "clean_rebuild" => {
            // 彻底删除 db 后全新重建（不经过 open_self_healing 的 is_initialized 分支）
            let codegraph_dir = root.join(".codegraph");
            let _ = std::fs::remove_dir_all(&codegraph_dir);
            std::fs::create_dir_all(&codegraph_dir).expect("mkdir");
            let cg = cncoder_codegraph::CodeGraph::init(&root).expect("init");
            cg.index_all::<fn(&cncoder_codegraph::IndexProgress)>(None)
                .expect("index_all");
            drop(cg);
            let cg2 = cncoder_codegraph::CodeGraph::open(&root).expect("open");
            println!("clean_rebuild is_healthy = {}", cg2.is_healthy());
            match cg2.search("MonitorController", &Default::default()) {
                Ok(r) => println!("clean_rebuild search OK: {} results", r.len()),
                Err(e) => println!("clean_rebuild search ERROR: {:?}", e),
            }
        }
        "corrupt_probe" => {
            // 复制健康 db → 绕过触发器直接改 nodes 表制造 FTS 索引与内容不一致
            // → 验证 is_healthy 能识别损坏（返回 false）
            let fresh = std::env::temp_dir().join("cg_corrupt_test");
            let _ = std::fs::remove_dir_all(&fresh);
            std::fs::create_dir_all(&fresh).expect("mkdir");
            std::fs::write(
                fresh.join("main.py"),
                "class MonitorController:\n    def index(self): pass\n",
            )
            .expect("write");
            let cg = cncoder_codegraph::CodeGraph::init(&fresh).expect("init");
            cg.index_all::<fn(&cncoder_codegraph::IndexProgress)>(None)
                .expect("index_all");
            drop(cg);

            // 绕过触发器直接改 nodes 表（不触发 FTS 同步）→ 索引与内容不一致
            let db = fresh.join(".codegraph/codegraph.db");
            let mut conn = Connection::open(&db).expect("open conn");
            conn.execute_batch(
                "PRAGMA foreign_keys=OFF;
                 UPDATE nodes SET name='XXXXXXXX' WHERE name='MonitorController';",
            )
            .expect("corrupt");
            drop(conn);

            let cg2 = cncoder_codegraph::CodeGraph::open(&fresh).expect("open");
            println!("corrupt is_healthy = {}", cg2.is_healthy());
            match cg2.search("MonitorController", &Default::default()) {
                Ok(r) => println!("corrupt search OK: {} results", r.len()),
                Err(e) => println!("corrupt search ERROR: {:?}", e),
            }
        }
        "probe_copy" => {
            // 用 CG_ROOT 指向含损坏 db 的目录，检验 is_healthy 与 search
            let cg = cncoder_codegraph::CodeGraph::open(&root).expect("open");
            println!("probe is_healthy = {}", cg.is_healthy());
            match cg.search("MonitorController", &Default::default()) {
                Ok(r) => println!("probe search OK: {} results", r.len()),
                Err(e) => println!("probe search ERROR: {:?}", e),
            }
        }
        _ => {
            let cg = CodeGraph::open_self_healing(&root).expect("self_healing");
            println!("self_healing done, is_healthy = {}", cg.is_healthy());
            match cg.search("MonitorController", &Default::default()) {
                Ok(r) => println!("search OK: {} results", r.len()),
                Err(e) => println!("search ERROR: {:?}", e),
            }
        }
    }
}
