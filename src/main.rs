use koto::cli::{parse_app, report_failure, run};

fn main() {
    // Registered first, so it runs last: whatever the other exit hooks
    // queue is still sent.
    koto::exit::register(koto::cli::flush_session_records);
    let app = parse_app();
    // Both arms end in the exit helper, so a command's exit hooks run on a
    // normal return as they do on an error.
    let code = match run(app) {
        Ok(()) => 0,
        Err(e) => report_failure(&e),
    };
    koto::exit::exit(code);
}
