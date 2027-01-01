//! Glide by Yune, a product of Eris Labs.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg_attr(not(windows), allow(dead_code))]
mod mic_select;
mod mic_watch;
mod orchestrator;
mod platform;
#[cfg(test)]
mod tests;
#[cfg(windows)]
mod win;

fn main() {
    #[cfg(windows)]
    {
        std::process::exit(win::run());
    }
    #[cfg(not(windows))]
    {
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a == "--report") {
            print_report(args.get(2).map(String::as_str));
            return;
        }
        eprintln!("Glide by Yune is a Windows application. On this OS only `glide --report <metrics.jsonl>` is available.");
    }
}

#[cfg(not(windows))]
fn print_report(path: Option<&str>) {
    let Some(p) = path else {
        eprintln!("usage: glide --report <metrics.jsonl>");
        return;
    };
    let recs: Vec<glide_core::metrics::InteractionRecord> =
        std::fs::read_to_string(p).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    print!("{}", glide_core::metrics::report(&recs));
}
