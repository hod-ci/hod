//! `guards:` on a job (design/components.md, section 10): `lifetime:
//! job` components that run beside the steps, from before the first to
//! after the last.

use kiln_proto::kiln::v1 as ir;

use super::{Compiler, Scope};
use crate::diag::Pos;
use crate::yaml::{Kind, Node};

impl Compiler<'_> {
    /// A job's `guards:`: each `{uses, with}`, its component a guard, at
    /// most one of them the job's gateway.
    pub(super) fn guards(&mut self, n: &Node, what: &str, scope: Scope<'_>) -> Vec<ir::Guard> {
        let what = format!("{what}: guards");
        let Kind::Seq(items) = &n.kind else {
            self.diags.add(
                n.pos,
                format!("{what} must be a list, such as [{{uses: kiln/egress-guard@v1}}]"),
            );
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut gateway: Option<String> = None;
        for (i, item) in items.iter().enumerate() {
            let what = format!("{what}: {}", i + 1);
            let entries = self.mapping(item, &what);
            self.check_keys(&entries, super::keys::GUARD_KEYS, &[], &what);
            let Some(uses) = entries.iter().find(|e| e.key == "uses") else {
                self.diags
                    .add(item.pos, format!("{what}: missing required key \"uses\""));
                continue;
            };
            let Some(m) = self.component(&uses.value, &what) else {
                continue;
            };
            if m.template.is_some() || m.ir.lifetime != "job" {
                self.diags.add(
                    uses.value.pos,
                    format!(
                        "{what}: uses: {} isn't a guard: a guard's component.yaml has lifetime: job",
                        m.ir.origin
                    ),
                );
                continue;
            }
            if !m.ir.gateway {
                self.diags.add(
                    uses.value.pos,
                    format!(
                        "{what}: uses: {}: only guards that are the job's gateway (needs: {{gateway: true}}) are supported so far",
                        m.ir.origin
                    ),
                );
                continue;
            }
            {
                if let Some(first) = &gateway {
                    self.diags.add(
                        uses.value.pos,
                        format!(
                            "{what}: {} and {first} are both gateways; a job has one way out",
                            m.ir.origin
                        ),
                    );
                    continue;
                }
                gateway = Some(m.ir.origin.clone());
            }
            let with = entries.iter().find(|e| e.key == "with").map(|e| &e.value);
            let at = item.pos;
            let with = self.with_inputs(with, &m, &what, at, scope);
            out.push(ir::Guard {
                component: buffa::MessageField::some(m.ir.clone()),
                with,
                ..Default::default()
            });
        }
        out
    }

    /// Reports a guard used as a step.
    pub(super) fn not_a_guard(
        &mut self,
        m: &super::component::Manifest,
        what: &str,
        at: Pos,
    ) -> bool {
        if m.ir.lifetime == "job" {
            self.diags.add(
                at,
                format!(
                    "{what}: uses: {} is a guard, which runs for the whole job: list it in the job's guards:, not as a step",
                    m.ir.origin
                ),
            );
            return false;
        }
        true
    }
}
