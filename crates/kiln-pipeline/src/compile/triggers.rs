//! `on:`: the triggers a pipeline runs for.

use buffa::MessageField;
use kiln_proto::kiln::v1 as ir;

use super::matrix::null_at;
use super::{Compiler, Entry, TRIGGER_FUTURE, TRIGGER_KEYS};
use crate::yaml::{Kind, Node};

impl Compiler<'_> {
    /// `on: [push, pull_request]` or a mapping with filters.
    pub(super) fn triggers(&mut self, n: &Node) -> ir::Triggers {
        let mut t = ir::Triggers::default();
        if let Kind::Seq(items) = &n.kind {
            for item in items {
                let Some(name) = self.scalar(item, "on item") else {
                    continue;
                };
                let entry = Entry {
                    key: name.clone(),
                    key_pos: item.pos,
                    value: null_at(item.pos),
                };
                self.check_keys(
                    std::slice::from_ref(&entry),
                    TRIGGER_KEYS,
                    TRIGGER_FUTURE,
                    "on",
                );
                self.set_trigger(&mut t, &name, &entry.value);
            }
            return t;
        }
        let entries = self.mapping(n, "on");
        self.check_keys(&entries, TRIGGER_KEYS, TRIGGER_FUTURE, "on");
        for e in &entries {
            self.set_trigger(&mut t, &e.key, &e.value);
        }
        t
    }

    pub(super) fn set_trigger(&mut self, t: &mut ir::Triggers, name: &str, filters: &Node) {
        match name {
            "push" => {
                let mut push = ir::PushTrigger::default();
                let entries = self.mapping(filters, "on.push");
                self.check_keys(
                    &entries,
                    super::keys::PUSH_KEYS,
                    super::keys::PUSH_FUTURE,
                    "on.push",
                );
                for e in &entries {
                    match e.key.as_str() {
                        "branches" => {
                            push.branches = self.string_list(&e.value, "on.push.branches")
                        }
                        "tags" => push.tags = self.string_list(&e.value, "on.push.tags"),
                        _ => {}
                    }
                }
                t.push = MessageField::some(push);
            }
            "pull_request" => {
                let mut pr = ir::PullRequestTrigger::default();
                let entries = self.mapping(filters, "on.pull_request");
                self.check_keys(
                    &entries,
                    super::keys::PULL_REQUEST_KEYS,
                    super::keys::PULL_REQUEST_FUTURE,
                    "on.pull_request",
                );
                for e in &entries {
                    if e.key == "branches" {
                        pr.branches = self.string_list(&e.value, "on.pull_request.branches");
                    }
                }
                t.pull_request = MessageField::some(pr);
            }
            _ => {}
        }
    }
}
