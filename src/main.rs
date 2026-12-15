use std::env;

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    rsluau::cli::run_cli(&args);
}
