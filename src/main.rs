fn main() {
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    if args.is_empty() {
        if let Err(error) = akerflux::ui::run() {
            eprintln!("akerflux: {error}");
            std::process::exit(1);
        }
        return;
    }
    std::process::exit(akerflux::cli::run(args));
}
