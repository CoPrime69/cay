//! The bench runner. Never shipped.

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("eval") => cay_bench::eval::run(&args).map(|report| (report, true)),
        Some("eval-router") => cay_bench::eval_router::run(&args).map(|o| (o.report, o.pass)),
        Some("router-assets") => cay_bench::eval_router::router_assets(&args).map(|r| (r, true)),
        Some("personal") => cay_bench::personal::run(&args).map(|report| (report, true)),
        Some("size") => cay_bench::size::run(&args).map(|o| (o.report, o.pass)),
        #[cfg(windows)]
        Some("clicks") => cay_bench::clicks::run(&args).map(|o| (o.report, o.pass)),
        #[cfg(windows)]
        Some("page") => cay_bench::page::run(&args).map(|o| (o.report, o.pass)),
        #[cfg(windows)]
        Some("s28") => cay_bench::s28::run(&args).map(|o| (o.report, o.pass)),
        _ => cay_bench::eval_text::run(&args).map(|report| (report, true)),
    };
    match result {
        Ok((report, pass)) => {
            print!("{report}");
            if pass {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}
