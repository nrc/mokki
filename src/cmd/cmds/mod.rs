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
    Command::filter(),
    Command::search(),
    Command::sort(),
    Command::columns(),
];

pub const CMD_HELP_BREAKS: [bool; 6] = [false, true, false, false, true, false];
