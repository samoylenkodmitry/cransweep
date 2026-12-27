//! `cransweep --list`: the scan as text, without the window. It deletes
//! nothing.

use std::time::Duration;

use crate::fsutil::{ago, bytes};
use crate::history::History;
use crate::rules::{self, Env};
use crate::store::scan_rule;

pub fn print() {
    let env = Env::read();
    let age = History::load().old_after.map(Duration::from_secs);
    for rule in rules::active() {
        let items = scan_rule(rule, &env, age);
        let total: u64 = items.iter().map(|item| item.bytes).sum();
        println!("\n{}  {}", rule.title, bytes(total));
        for line in env.told(rule.id) {
            println!("  {}", line.text);
        }
        for item in items {
            let age = item
                .newest
                .map(|newest| ago(env.now, newest))
                .unwrap_or_default();
            let busy = item
                .busy
                .map(|busy| format!("  [stays: {busy}]"))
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
            println!(
                "  {:>9}  {:<40}  {:<12}{busy}\n             {}{note}",
                bytes(item.bytes),
                item.label,
                age,
                item.detail
            );
        }
    }
}
