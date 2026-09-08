use crate::cmd::Command;

mod columns;
mod exit;
mod filter;
mod help;
mod search;
mod sort;

pub const COMMANDS: [Command; 6] = [
    Command::help(),
    Command::exit(),
    Command::columns(),
    Command::sort(),
    Command::filter(),
    Command::search(),
];
