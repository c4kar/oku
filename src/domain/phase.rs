use crate::store::Phase;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TeachEvent {
    /// Clean `probe_done` tool result.
    ProbeDone,
    /// `plan_init` accepted (never advances to `Teach` on its own).
    PlanInit,
    /// First `quiz`/`explain` call carrying a valid non-empty `nodeId`.
    TaggedTeachQuestion { node_id: String },
}

/// Exact phase machine invariant:
/// `Probe --(ProbeDone)--> Plan --(first nodeId-tagged quiz/explain)--> Teach`.
pub fn advance_teach_phase(current: Phase, event: &TeachEvent) -> Phase {
    match (current, event) {
        (Phase::Probe, TeachEvent::ProbeDone) => Phase::Plan,
        (Phase::Plan, TeachEvent::TaggedTeachQuestion { node_id })
            if !node_id.trim().is_empty() =>
        {
            Phase::Teach
        }
        _ => current,
    }
}

/// Turn-scoped single-active-problem gate for practice mode.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PracticeGate {
    active: bool,
}

impl PracticeGate {
    pub fn new(active: bool) -> Self {
        Self { active }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn start_problem(&mut self) -> Result<(), &'static str> {
        if self.active {
            return Err("a practice problem is already active; conclude it before posing another");
        }
        self.active = true;
        Ok(())
    }

    pub fn conclude_problem(&mut self) -> Result<(), &'static str> {
        if !self.active {
            return Err("no active practice problem to conclude");
        }
        self.active = false;
        Ok(())
    }

    pub fn dismiss_problem(&mut self) {
        self.active = false;
    }
}
