//! 从 Cargo 的构建产物生成供服务二进制嵌入的文件清单。

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::Path;

pub(crate) fn write_manifest(out_dir: &Path, directory: &str) -> io::Result<()> {
    let root = out_dir.join(directory);
    let mut files = Vec::new();
    collect_files(&root, &mut files)?;
    files.sort_unstable();

    let output = File::create(out_dir.join(format!("{directory}.rs")))?;
    let mut output = BufWriter::new(output);
    writeln!(output, "&[")?;
    for relative in &files {
        let path = format!("/{directory}/{relative}");
        writeln!(
            output,
            "    ({relative:?}, include_bytes!(concat!(env!(\"OUT_DIR\"), {path:?}))),"
        )?;
    }
    writeln!(output, "]")?;
    output.flush()
}

fn collect_files(root: &Path, files: &mut Vec<String>) -> io::Result<()> {
    let mut directories = vec![root.to_path_buf()];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                directories.push(path);
            } else if kind.is_file() {
                let relative = path.strip_prefix(root).map_err(io::Error::other)?;
                let name = relative.to_str().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "构建资源路径必须是 UTF-8")
                })?;
                files.push(name.replace(std::path::MAIN_SEPARATOR, "/"));
            }
        }
    }
    Ok(())
}
