//! Two things are embedded at compile time.
//!
//! server/database/postgres_migrations/*.sql in filename order, exactly the
//! set and order Go's `//go:embed` + `ReadDir` applies. The files stay in
//! one place so Go and Rust can never run different schemas.
//!
//! The web client, when `HICHAT_EMBED_FRONTEND_DIR` names its build
//! directory (client/dist): what Go does with `//go:embed all:dist` in
//! server/static. Without the variable nothing is embedded and the binary
//! has no client of its own (it can still be given one at run time with
//! `HICHAT_FRONTEND_DIR`), which is how CI and the tests build it.
use std::fmt::Write as _;
use std::path::PathBuf;

#[path = "src/frontend_tree.rs"]
mod frontend_tree;

fn main() {
    migrations();
    frontend();
}

/// Writes `frontend_embed.rs`: the files `all:<dir>` embeds, as
/// `(name, include_bytes!(path))` in name order, or `None`.
///
/// The build stops where `go build` stops: on a directory that cannot be
/// read, on a file name go:embed refuses, and on a directory with nothing
/// to embed. A directory whose index.html is missing or empty builds, as
/// in Go; the server then runs without a client.
fn frontend() {
    const VAR: &str = "HICHAT_EMBED_FRONTEND_DIR";
    println!("cargo:rerun-if-env-changed={VAR}");
    println!("cargo:rerun-if-changed=src/frontend_tree.rs");
    let mut out = String::from(
        "/// The client build embedded at compile time, as (name, bytes) in name\n\
         /// order; None when HICHAT_EMBED_FRONTEND_DIR was not set for the build.\n\
         pub(crate) static EMBEDDED: Option<&[(&str, &[u8])]> = ",
    );
    match std::env::var_os(VAR).filter(|v| !v.is_empty()) {
        None => out.push_str("None;\n"),
        Some(dir) => {
            let shown = PathBuf::from(&dir).display().to_string();
            // A relative path is taken from the package directory, where
            // cargo runs this script.
            let root = PathBuf::from(&dir)
                .canonicalize()
                .unwrap_or_else(|e| panic!("{VAR} {shown}: {e}"));
            println!("cargo:rerun-if-changed={}", root.display());
            let walked =
                frontend_tree::walk(&root).unwrap_or_else(|e| panic!("{VAR} {shown}: {e}"));
            if let Some(name) = walked.refused.first() {
                panic!("{VAR} {shown}: cannot embed file {name}: invalid name");
            }
            if walked.files.is_empty() {
                panic!("{VAR} {shown}: cannot embed directory: contains no embeddable files");
            }
            out.push_str("Some(&[\n");
            for (name, path) in &walked.files {
                let path = path
                    .to_str()
                    .unwrap_or_else(|| panic!("{VAR} {shown}: {name}: path is not UTF-8"));
                writeln!(out, "    ({name:?}, include_bytes!({path:?})),").unwrap();
            }
            out.push_str("]);\n");
        }
    }
    let dest = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("frontend_embed.rs");
    std::fs::write(dest, out).unwrap();
}

fn migrations() {
    let dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../server/database/postgres_migrations");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("server/database/postgres_migrations")
        .map(|e| {
            e.expect("dir entry")
                .file_name()
                .into_string()
                .expect("utf-8 name")
        })
        .filter(|n| n.ends_with(".sql"))
        .collect();
    names.sort();
    let mut out = String::from("pub static POSTGRES_MIGRATIONS: &[(&str, &str)] = &[\n");
    for name in &names {
        let path = dir.join(name).canonicalize().expect("migration path");
        println!("cargo:rerun-if-changed={}", path.display());
        writeln!(
            out,
            "    ({name:?}, include_str!({:?})),",
            path.display().to_string()
        )
        .unwrap();
    }
    out.push_str("];\n");
    let dest = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("postgres_migrations.rs");
    std::fs::write(dest, out).unwrap();
}
