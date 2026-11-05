use std::time::Instant;

use anyhow::Result;

macro_rules! say {
    ($($arg:tt)*) => { println!("skybox vm: {}", format_args!($($arg)*)) };
}

macro_rules! detail {
    ($($arg:tt)*) => { println!("skybox vm:     {}", format_args!($($arg)*)) };
}

macro_rules! warn {
    ($($arg:tt)*) => { eprintln!("skybox vm: warning: {}", format_args!($($arg)*)) };
}

/// One named stage: a label and a function over the shared context.
pub type Stage<T> = (&'static str, fn(&mut T) -> Result<()>);

/// Run named stages in order, printing a header and a timing line for each.
///
/// The stage table is the one place the order is visible; keeping every stage
/// independent makes a failure name the phase instead of the last command.
pub fn run_stages<T>(ctx: &mut T, stages: &[Stage<T>]) -> Result<()> {
    let total = stages.len();
    for (index, (name, stage)) in stages.iter().enumerate() {
        say!("[{}/{}] {}", index + 1, total, name);
        let started = Instant::now();
        if let Err(error) = stage(ctx) {
            detail!("failed after {:.2}s", started.elapsed().as_secs_f64());
            return Err(error);
        }
        detail!("ok ({:.2}s)", started.elapsed().as_secs_f64());
    }
    Ok(())
}
