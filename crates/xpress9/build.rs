use std::path::Path;

fn main() {
    // 注意: 不要 canonicalize(), 否则 Windows 上会带 \\?\ 前缀, cl.exe 认不出来.
    let vendor = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("vendor")
        .join("xpress9");

    let include = vendor.join("include");
    let src = vendor.join("src");

    let sources = [
        "Xpress9Wrapper.c",
        "Xpress9DecLz77.c",
        "Xpress9DecHuffman.c",
        "Xpress9EncLz77.c",
        "Xpress9EncHuffman.c",
        "Xpress9Misc.c",
    ];

    for name in sources {
        let path = src.join(name);
        assert!(path.exists(), "缺少 C 源码: {}", path.display());
    }

    let mut build = cc::Build::new();
    build
        .include(&include)
        .warnings(false)
        // Windows 下静态编译必须关掉 dllimport
        .define("BUILD_STATIC", None)
        .opt_level(2);

    for name in sources {
        build.file(src.join(name));
    }

    build.compile("xpress9");

    println!("cargo:rerun-if-changed={}", src.display());
    println!("cargo:rerun-if-changed={}", include.display());
}
