//! 临时探针：解析新语法并打印 AST 命名节点类型（task: 编写正确提取器）
#![cfg(test)]

use tree_sitter::Parser;

fn probe(label: &str, lang: tree_sitter::Language, src: &str) {
    let mut parser = Parser::new();
    parser.set_language(&lang).expect("set language");
    let tree = parser.parse(src, None).expect("parse");
    let mut buf = String::new();
    walk(tree.root_node(), src, &mut buf, 0, 4);
    println!("########## {} ##########\n{}", label, buf);
}

fn walk(node: tree_sitter::Node, src: &str, buf: &mut String, depth: usize, max: usize) {
    if depth > max {
        return;
    }
    let text = &src[node.start_byte()..node.end_byte()];
    let text = text.replace('\n', " ");
    let t: String = if text.len() > 40 {
        format!("{}…", &text[..40.min(text.len())])
    } else {
        text
    };
    buf.push_str(&format!(
        "{}{} :: [{}]\n",
        "  ".repeat(depth),
        node.kind(),
        t
    ));

    if depth < max {
        let count = node.named_child_count();
        for i in 0..count {
            if let Some(child) = node.named_child(i) {
                walk(child, src, buf, depth + 1, max);
            }
        }
    }
}

#[test]
fn probe_r() {
    let raw = tree_sitter_r::LANGUAGE.into_raw();
    let lang = unsafe {
        tree_sitter::Language::from_raw(raw() as *const tree_sitter::ffi::TSLanguage)
    };
    probe(
        "R",
        lang,
        r#"
add_two <- function(x, y) {
  x + y
}
multiply <- function(a, b) a * b
"#,
    );
}

#[test]
fn probe_scala() {
    probe(
        "Scala",
        tree_sitter_scala::language(),
        r#"
class Greeter(name: String) {
  def greet(prefix: String): String = prefix + name
}
object Main {
  def main(args: Array[String]): Unit = {
    println("hi")
  }
}
trait Shape {
  def area(): Double
}
case class Point(x: Int, y: Int)
type Alias = List[Int]
"#,
    );
}

#[test]
fn probe_bash() {
    probe(
        "Bash",
        tree_sitter_bash::language(),
        r#"
#!/bin/bash
greet() {
  echo "hello $1"
}
foo=bar
export BAZ=qux
function usage {
  echo "usage"
}
"#,
    );
}

#[test]
fn probe_haskell() {
    probe(
        "Haskell",
        tree_sitter_haskell::language(),
        r#"
module Main where
import Data.List (sort)
import qualified Data.Map as M
type Name = String
greet :: String -> String
greet name = "Hello, " ++ name
data Point = Point Int Int
class Shape a where
  area :: a -> Double
main :: IO ()
main = putStrLn (greet "world")
"#,
    );
}