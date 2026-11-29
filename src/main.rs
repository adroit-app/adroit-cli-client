fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(adroit_cli_client::cli::run(&args));
}
