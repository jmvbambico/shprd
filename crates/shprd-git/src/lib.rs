//! Worktrees, scopes, integration branch, archive refs, janitor.
//!
//! Everything here is real git, driven through [`std::process::Command`] and
//! never a shell, so a branch name or a path can never turn into a command.

pub mod archive;
pub mod build_cache;
pub mod changed;
pub mod forge;
pub mod forge_cache;
pub mod gate;
pub mod git;
pub mod history;
pub mod integrate;
pub mod janitor;
pub mod land;
pub mod sweep;
pub mod sync;
pub mod update;
pub mod worktree;
