//! Publications, adoptions and the process they run in, with the installed `git`.

#[cfg(unix)]
mod adopt;
mod commit;
mod layout;
mod maintenance;
mod process;
mod recorded;
mod remote;
#[cfg(unix)]
mod repositories;
mod signing;
#[cfg(unix)]
mod unchanged;
