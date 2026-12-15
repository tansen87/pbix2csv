use std::path::Path;

fn main() {
    // 不要 canonicalize: Windows 上会带 \\?\ 前缀, cl.exe 认不出来
    let vendor = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("vendor")
        .join("xmhuffman");

    let src = vendor.join("src").join("xmhuffman_kernel.c");
    assert!(src.exists(), "缺少 C 源码: {}", src.display());

    let mut build = cc::Build::new();
    build
        .include(vendor.join("include"))
        .warnings(false)
        .opt_level(2)
        .file(&src);

    build.compile("xmhuffman");

    println!("cargo:rerun-if-changed={}", src.display());
    println!(
        "cargo:rerun-if-changed={}",
        vendor.join("include").display()
    );
}
