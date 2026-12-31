//! The nsh guide, whose blocks of Rust and TOML are excerpts of this example: each one is in the file that the line
//! before it names.

use std::fs;
use std::path::{Path, PathBuf};

/// A block of code of the guide.
struct Block {
    /// What follows the fence: `rust,ignore`, `toml`.
    language: String,
    code: String,
    /// The file of the example that the line before the block names, from the example's directory.
    file: Option<String>,
}

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn blocks() -> Vec<Block> {
    let guide = example().join("../../docs/guides/nsh.md");
    let markdown = fs::read_to_string(&guide).expect("the guide is in docs/guides");
    let mut lines = markdown.lines();
    let mut found = Vec::new();
    let mut caption = "";

    while let Some(line) = lines.next() {
        let Some(language) = line.strip_prefix("```") else {
            if !line.trim().is_empty() {
                caption = line;
            }

            continue;
        };
        let code: Vec<&str> = lines.by_ref().take_while(|line| *line != "```").collect();

        found.push(Block {
            language: language.into(),
            code: code.join("\n"),
            file: named(caption),
        });
        caption = "";
    }

    found
}

/// The file of `examples/nsh/` that `caption` names, up to the end of its path.
fn named(caption: &str) -> Option<String> {
    let (_, path) = caption.split_once("examples/nsh/")?;
    let end = path
        .find(|c: char| matches!(c, ')' | '`' | '#') || c.is_whitespace())
        .unwrap_or(path.len());

    Some(path[..end].into())
}

#[test]
fn each_excerpt_is_in_its_file() {
    let excerpts: Vec<Block> = blocks()
        .into_iter()
        .filter(|block| block.file.is_some())
        .collect();

    assert!(excerpts.len() > 5, "the guide's excerpts were not found");

    for block in excerpts {
        let file = block.file.expect("an excerpt names its file");
        let source = fs::read_to_string(example().join(&file))
            .unwrap_or_else(|error| panic!("examples/nsh/{file}: {error}"));

        assert!(
            source.contains(&block.code),
            "examples/nsh/{file} does not hold the guide's excerpt:\n{}",
            block.code
        );
    }
}

#[test]
fn each_rust_and_toml_block_is_an_excerpt() {
    for block in blocks() {
        let first = block.code.lines().next().unwrap_or_default();

        if block.language.starts_with("rust") {
            // An excerpt does not compile alone: the guides' crate must not run it.
            assert_eq!(block.language, "rust,ignore", "{first}");
        }

        if block.language.starts_with("rust") || block.language == "toml" {
            assert!(
                block.file.is_some(),
                "no file named before the block: {first}"
            );
        }

        assert!(
            !block.language.is_empty(),
            "a block with no language is Rust to rustdoc: {first}"
        );
    }
}
