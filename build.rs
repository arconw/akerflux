fn main() {
    configure_qt_wheel();
    slint_build::compile_with_config(
        "ui/app.slint",
        slint_build::CompilerConfiguration::new()
            .with_style("material".into())
            .with_debug_info(cfg!(debug_assertions)),
    )
    .unwrap();
}

fn configure_qt_wheel() {
    println!("cargo:rustc-check-cfg=cfg(akerflux_qt_wheel)");
    if std::env::var("DEP_I_SLINT_BACKEND_QT_SUPPORTS_NATIVE_STYLE").as_deref() != Ok("1") {
        return;
    }

    // Use the same Qt SDK and flags as Slint, including custom qmake installations.
    let include_path = std::env::var_os("DEP_QT_INCLUDE_PATH").expect("Qt headers");
    let flags = std::env::var("DEP_QT_COMPILE_FLAGS").expect("Qt compiler flags");
    println!("cargo:rerun-if-changed=src/ui/qt_wheel.cpp");
    let mut build = cc::Build::new();
    build
        .cpp(true)
        .std("c++17")
        .define("QT_NO_OPENGL", None)
        .include(include_path)
        .file("src/ui/qt_wheel.cpp");
    for flag in flags.split_terminator(';') {
        build.flag(flag);
    }
    build.compile("akerflux_qt_wheel");
    println!("cargo:rustc-cfg=akerflux_qt_wheel");
}
