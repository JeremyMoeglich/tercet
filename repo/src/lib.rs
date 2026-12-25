//! Repository and filesystem access for Tercet. Callers own scheduling,
//! cancellation and presentation. A scan describes a comparison. Only
//! checkout::Plan::apply switches a worktree or creates one.

pub mod checkout;
pub mod claim;
pub mod files;
pub mod git;
pub mod history;
pub mod host;
pub mod location;
pub mod pair;
pub mod process;
pub mod remote;
pub mod revisions;
pub mod scratch;
pub mod watch;
#[cfg(windows)]
pub mod windows_file;

use process::command;

#[cfg(any(test, feature = "fixtures"))]
pub mod fixtures;
#[cfg(test)]
mod tests;
