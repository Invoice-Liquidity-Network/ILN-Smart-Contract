//! Issue #1448: raw-XDR event snapshots.
//!
//! Records every contract event (topics and data, as base64 XDR) emitted by
//! the contracts under test, step by step, and compares the result with a
//! committed golden file under `<crate>/event_snapshots/`. The goldens were
//! captured before the `#[contractevent]` migration, so a passing test
//! proves the on-chain encoding did not change.
//!
//! Regenerate intentionally (and document the change in `docs/events.md`):
//! `UPDATE_EVENT_SNAPSHOTS=1 cargo test event_snapshot`.

#![allow(dead_code)]

extern crate std;

use soroban_sdk::xdr::{ContractEventBody, Limits, ScVal, ScVec, WriteXdr};
use soroban_sdk::{testutils::Events as _, Address, Env};
use std::{format, string::String, vec::Vec};

pub struct EventRecorder {
    contracts: Vec<Address>,
    lines: Vec<String>,
}

impl EventRecorder {
    /// Record only events emitted by `contracts` (token transfers by SACs and
    /// other incidental events are ignored).
    pub fn new(contracts: &[&Address]) -> Self {
        Self {
            contracts: contracts.iter().map(|a| (*a).clone()).collect(),
            lines: Vec::new(),
        }
    }

    /// Record the events of the most recent invocation under `step`.
    pub fn capture(&mut self, env: &Env, step: &str) {
        let all = env.events().all();
        for contract in &self.contracts {
            for event in all.filter_by_contract(contract).events() {
                let ContractEventBody::V0(body) = &event.body;
                let name = match body.topics.first() {
                    Some(ScVal::Symbol(sym)) => String::from(sym.to_utf8_string_lossy()),
                    _ => String::from("-"),
                };
                let topics = ScVal::Vec(Some(ScVec(body.topics.clone())))
                    .to_xdr_base64(Limits::none())
                    .unwrap();
                let data = body.data.to_xdr_base64(Limits::none()).unwrap();
                self.lines
                    .push(format!("{step}\t{name}\t{topics}\t{data}"));
            }
        }
    }

    /// Compare with (or, with `UPDATE_EVENT_SNAPSHOTS=1`, write) the golden
    /// file at `path`.
    pub fn assert_matches(&self, path: &str) {
        let actual = self.lines.join("\n") + "\n";
        if std::env::var("UPDATE_EVENT_SNAPSHOTS").is_ok() {
            std::fs::create_dir_all(std::path::Path::new(path).parent().unwrap()).unwrap();
            std::fs::write(path, &actual).unwrap();
            return;
        }
        let expected = std::fs::read_to_string(path)
            .unwrap_or_else(|_| panic!("missing event snapshot {path}; run with UPDATE_EVENT_SNAPSHOTS=1"));
        if expected != actual {
            let exp: Vec<&str> = expected.lines().collect();
            let act: Vec<&str> = actual.lines().collect();
            for i in 0..exp.len().max(act.len()) {
                let (e, a) = (exp.get(i), act.get(i));
                if e != a {
                    panic!(
                        "event snapshot {path} differs at event #{i}\n  expected: {e:?}\n  actual:   {a:?}"
                    );
                }
            }
        }
    }

    pub fn len(&self) -> usize {
        self.lines.len()
    }
}
