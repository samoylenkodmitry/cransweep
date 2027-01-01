//! `cransweep --list`: the scan as text, without the window. It deletes
//! nothing.

use std::io::{self, Write};
use std::time::Duration;

use crate::files;
use crate::fsutil::{ago, bytes};
use crate::history::History;
use crate::model::Item;
use crate::programs;
use crate::rules::{self, Env};
use crate::store::scan_rule;
use crate::system;

pub fn print() {
    // The reader of a pipe, such as `head`, can go before the end.
    let _ = write(&mut io::stdout().lock());
}

fn write(out: &mut impl Write) -> io::Result<()> {
    let env = Env::read();
    let age = History::load().old_after.map(Duration::from_secs);
    if let Some(line) = programs::swap_line(system::swap(env.now)) {
        writeln!(out, "{line}")?;
    }
    for rule in rules::active() {
        let items = scan_rule(rule, &env, age);
        let (items, more) = if rule.files() {
            files::largest(items)
        } else {
            (items, None)
        };
        // Programs hold memory and no disk space.
        let size = |item: &Item| {
            if rule.programs() {
                item.memory
            } else {
                item.bytes
            }
        };
        let total: u64 = items.iter().map(size).sum();
        let of = if rule.programs() { " of memory" } else { "" };
        writeln!(out, "\n{}  {}{of}", rule.title, bytes(total))?;
        for line in env.told(rule.id).into_iter().chain(more) {
            writeln!(out, "  {}", line.text)?;
        }
        for item in items {
            let size = size(&item);
            let age = item
                .newest
                .map(|newest| ago(env.now, newest))
                .unwrap_or_default();
            let busy = item
                .busy
                .map(|busy| format!("  [stays: {busy}]"))
                .or(item.in_use.map(|used| format!("  [in use: {used}]")))
                .unwrap_or_else(|| {
                    if item.optional {
                        "  [no tick]".to_owned()
                    } else {
                        String::new()
                    }
                });
            let note = item
                .note
                .map(|note| format!("\n             {note}"))
                .unwrap_or_default();
            writeln!(
                out,
                "  {:>9}  {:<40}  {:<12}{busy}\n             {}{note}",
                bytes(size),
                item.label,
                age,
                item.detail
            )?;
        }
    }
    Ok(())
}
