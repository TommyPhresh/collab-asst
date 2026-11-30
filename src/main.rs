
use std::path::Path;
use std::process::ExitCode;

mod config;
mod expr;
use config::life::{Domain, Life};
use expr::types::check_life;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("check") => {
            let path = args.get(2).map_or("data/life.yaml", String::as_str);
            check(Path::new(path))
        }
        _ => {
            eprintln!("collab-asst {}\nusage: collab_asst check [life.yaml]", env!("CARGO_PKG_VERSION"));
            ExitCode::from(2)
        }
    }
}

fn check(path: &Path) -> ExitCode {
    let loaded = match Life::load(path) {
        Ok(loaded) => loaded,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let exprs = match check_life(&loaded.life) {
        Ok(exprs) => exprs,
        Err(errs) => {
            eprintln!("error: {} problem(s) in expressions:", errs.len());
            for e in &errs {
                eprintln!("{}", e.render());
            }
            return ExitCode::FAILURE;
        }
    };
    println!(
        "ok: {} domains, {} arcs, {} people, {} expressions",
        Domain::ALL.len(),
        loaded.life.arcs.len(),
        loaded.people.len(),
        exprs.len(),
    );
    if !loaded.tbds.is_empty() {
        println!("{} settings still TBD:", loaded.tbds.len());
        for t in &loaded.tbds {
            println!("  - {t}");
        }
    }
    ExitCode::SUCCESS
}

