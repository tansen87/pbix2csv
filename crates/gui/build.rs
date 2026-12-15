// exe 的图标和版本信息要在链接期写进资源段, 运行时设窗口图标管不到资源管理器里那个.
// 没有资源编译器(rc.exe / windres)时不挡构建, 只是这个 exe 没图标.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    println!("cargo:rerun-if-changed=p2c.rc");
    println!("cargo:rerun-if-changed=icons/p2c.ico");

    let _ = embed_resource::compile("p2c.rc", embed_resource::NONE).manifest_optional();
}
