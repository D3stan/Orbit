mod access;
mod analysis;
mod protocol;
mod tools;

use std::{env, io};

fn main() -> anyhow::Result<()> {
    orbit_core::require_unprivileged()?;
    let Some(access) = access::Shares::parse(env::args_os().skip(1))? else {
        eprintln!("{}", access::USAGE);
        return Ok(());
    };
    match protocol::serve(io::stdin().lock(), io::stdout().lock(), &access) {
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        other => Ok(other?),
    }
}
