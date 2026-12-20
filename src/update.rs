//! The complete update: install (either mode), then restart if asked. Where the app
//! has to quit before its files can be replaced (Windows), it quits once the download
//! has passed its checks, and starts again whether or not the install worked.

use crate::error::{Error, ErrorCode, Result};
use crate::install::{self, InstallOptions, Mode};
use crate::progress::Event;
use crate::restart::{self, RestartSpec};
use crate::terminal;

/// Install, optionally restart, and finish with a `done` event. In
/// `Mode::Terminal` the install itself happens in a terminal window and its
/// progress is relayed; the restart is always done here, by the same code.
pub fn run(opts: &InstallOptions, restart: Option<&RestartSpec>, emit: &mut dyn FnMut(&Event)) -> Result<()> {
    if opts.env.windows && opts.mode == Mode::Terminal {
        return Err(Error::new(ErrorCode::Usage, "Terminal mode is for Linux package managers; on Windows use the default mode"));
    }
    let mut closed = false;
    let installed = if opts.mode == Mode::Terminal && !opts.in_terminal {
        terminal::install_via_terminal(opts, emit)?
    } else {
        let mut quit = |emit: &mut dyn FnMut(&Event)| match restart {
            Some(spec) => {
                restart::quit(spec, "Nothing was installed. Close the app yourself and try again.", emit)?;
                closed = true;
                Ok(())
            }
            None => Ok(()),
        };
        let result = install::install_after(opts, &mut quit, emit);
        if let (Err(_), true, Some(spec)) = (&result, closed, restart) {
            // Give the user their app back. What went wrong is the error to report.
            let _ = restart::launch_detached(&spec.argv);
        }
        result?
    };
    match restart {
        Some(spec) if closed => restart::start(spec, emit)?,
        Some(spec) => restart::restart(spec, emit)?,
        None => {}
    }
    emit(&Event::Done { version: installed.version, restarted: restart.is_some() });
    Ok(())
}
