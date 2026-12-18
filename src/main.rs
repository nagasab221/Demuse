use demuse::cli;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let word = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    let result = match word(0) {
        "ls" => cli::ls(word(1)),
        "get" => cli::get(&args[1..]),
        "verify" => cli::verify(word(1), std::path::Path::new(word(2))),
        "-h" | "--help" | "help" => {
            print!("{}", cli::HELP);
            Ok(())
        }
        _ => Ok(()),
    };
    if let Err(e) = result {
        eprintln!("demuse: {e}");
        std::process::exit(1);
    }
}
