//! Where each CPU is in going offline and coming back (K256): the
//! states, and who may move a CPU from one to the next.
//!
//! The scheduler's half - a CPU offered and queued nothing - is
//! `sched::Scheduler::offline`. This is the rest: whether the CPU was
//! then switched off by the firmware (PSCI's CPU_OFF on AArch64), or
//! idles because it could not be, and who may interrupt it and wait for
//! an answer.
//!
//! ```text
//!   ONLINE --begin_offline--> LEAVING --ask_power_off--> POWERING_OFF
//!     ^                          |  (no way to switch it off)  |   |
//!     |                          v                             |   | the CPU itself,
//!     |                        IDLING  <------refused----------+   | masked, timer and
//!     |                          |                                 v interface off
//!     +---- online <-- COMING <--+------------begin_online------- OFF
//! ```
//!
//! Only `OFF` is a CPU that answers nobody: it is set by the CPU
//! itself, with its interrupts masked, just before it asks the firmware
//! to switch it off. Anything that interrupts other CPUs and waits for
//! their answer (a TLB shootdown on the PC) leaves such a CPU out
//! (`to_ask`). An `IDLING` CPU still takes interrupts, and answers.
//! (On AArch64 a TLB flush is broadcast by the instruction and waits
//! for no answer; a CPU switched off is out of the shared domain, and
//! starts with an empty TLB.)

use core::sync::atomic::{AtomicU8, Ordering::SeqCst};

use crate::smp::{CpuSet, MAX_CPUS};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum State {
    Online = 0,
    /// Being taken offline: the scheduler draining it, its interrupts
    /// being moved.
    Leaving = 1,
    /// Asked to switch itself off: it does at its next idle look.
    PoweringOff = 2,
    /// Switched off by the firmware (or about to be, interrupts masked):
    /// answers nobody.
    Off = 3,
    /// Offline, but on: it idles with its ticks stopped, and answers
    /// interrupts. Where the firmware refused, or there is none (the PC).
    Idling = 4,
    /// Being brought back.
    Coming = 5,
}

impl State {
    fn from(value: u8) -> State {
        match value {
            0 => State::Online,
            1 => State::Leaving,
            2 => State::PoweringOff,
            3 => State::Off,
            4 => State::Idling,
            _ => State::Coming,
        }
    }
}

/// Another step on that CPU is under way, or it is not where the step
/// starts: the state it was in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Busy(pub State);

pub struct Cpus {
    state: [AtomicU8; MAX_CPUS],
}

impl Default for Cpus {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpus {
    pub const fn new() -> Cpus {
        Cpus { state: [const { AtomicU8::new(State::Online as u8) }; MAX_CPUS] }
    }

    pub fn state(&self, cpu: usize) -> State {
        self.state.get(cpu).map_or(State::Online, |state| State::from(state.load(SeqCst)))
    }

    /// `from` to `to`, if `cpu` is in `from`: one step, by one caller.
    fn step(&self, cpu: usize, from: State, to: State) -> Result<(), Busy> {
        let Some(state) = self.state.get(cpu) else { return Err(Busy(State::Online)) };
        state.compare_exchange(from as u8, to as u8, SeqCst, SeqCst).map(|_| ()).map_err(|now| Busy(State::from(now)))
    }

    /// Whoever takes `cpu` offline: first, so that a second taker, or
    /// one bringing it back meanwhile, is refused.
    pub fn begin_offline(&self, cpu: usize) -> Result<(), Busy> {
        self.step(cpu, State::Online, State::Leaving)
    }

    /// The scheduler refused (`sched::Offline`): online, as before.
    pub fn abort_offline(&self, cpu: usize) {
        let _ = self.step(cpu, State::Leaving, State::Online);
    }

    /// Drained and its interrupts moved: it may switch itself off.
    pub fn ask_power_off(&self, cpu: usize) -> Result<(), Busy> {
        self.step(cpu, State::Leaving, State::PoweringOff)
    }

    /// No way to switch it off here: it idles.
    pub fn keep_idling(&self, cpu: usize) -> Result<(), Busy> {
        self.step(cpu, State::Leaving, State::Idling)
    }

    /// The CPU's own idle loop: whether it is to switch itself off.
    pub fn off_wanted(&self, cpu: usize) -> bool {
        self.state(cpu) == State::PoweringOff
    }

    /// The CPU itself, interrupts masked, just before CPU_OFF: from now
    /// on nobody waits for its answer.
    pub fn going_off(&self, cpu: usize) -> Result<(), Busy> {
        self.step(cpu, State::PoweringOff, State::Off)
    }

    /// The firmware refused CPU_OFF: the CPU idles, and answers again.
    pub fn refused(&self, cpu: usize) {
        let _ = self.step(cpu, State::Off, State::Idling).or_else(|_| self.step(cpu, State::PoweringOff, State::Idling));
    }

    /// Whoever brings `cpu` back: the state it was in (`Off`, so it
    /// must be started again; or `Idling`).
    pub fn begin_online(&self, cpu: usize) -> Result<State, Busy> {
        for from in [State::Off, State::Idling] {
            if self.step(cpu, from, State::Coming).is_ok() {
                return Ok(from);
            }
        }
        Err(Busy(self.state(cpu)))
    }

    /// Back, or failed to start again: where it ends.
    pub fn end_online(&self, cpu: usize, started: bool) {
        let _ = self.step(cpu, State::Coming, if started { State::Online } else { State::Off });
    }

    /// The CPUs that answer nobody now.
    pub fn off(&self) -> CpuSet {
        let mut set = CpuSet::EMPTY;
        for (cpu, state) in self.state.iter().enumerate() {
            if state.load(SeqCst) == State::Off as u8 {
                set.insert(cpu);
            }
        }
        set
    }

    /// Of `candidates`, those that answer: any switched off left out.
    /// Only the candidates' own states are read - `off()` reads all
    /// MAX_CPUS of them, and was 130-190 cycles of every switch that
    /// poked nobody (sched-32).
    pub fn answering(&self, candidates: CpuSet) -> CpuSet {
        let mut set = candidates;
        for cpu in candidates.iter() {
            if self.state[cpu].load(SeqCst) == State::Off as u8 {
                set.remove(cpu);
            }
        }
        set
    }

    /// Of `candidates`, the CPUs to interrupt and wait for: not `me`
    /// (it does its own part itself), and none switched off.
    pub fn to_ask(&self, candidates: CpuSet, me: usize) -> CpuSet {
        self.answering(candidates.without(me))
    }

    /// The CPUs 1 to `others` a suspend or hibernation parks, and so
    /// starts again after (k256-offline-1): every one but those switched
    /// off - which are in INIT's wait already, have nothing to save, and
    /// stay off until brought back - and how many those are. Refused
    /// while any is part way off or back: one switching itself off may
    /// be halted with its interrupts off any moment, and would never
    /// answer the park; one being started is in the trampoline.
    pub fn to_park(&self, others: usize) -> Result<(CpuSet, usize), State> {
        let mut park = CpuSet::EMPTY;
        let mut off = 0;
        for cpu in 1..=others.min(MAX_CPUS - 1) {
            match self.state(cpu) {
                State::Off => off += 1,
                busy @ (State::PoweringOff | State::Coming) => return Err(busy),
                State::Online | State::Leaving | State::Idling => park.insert(cpu),
            }
        }
        Ok((park, off))
    }
}

/// Why a program's request to take a CPU offline or bring it back is
/// refused before anything is tried (K256, `call::CPU_STATE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// No CPU of that number runs here.
    NoSuchCpu,
    /// CPU 0: it keeps the time.
    KeepsTime,
    /// The only CPU online: there would be none.
    LastOnline,
    /// It is part way through going offline or coming back.
    MidChange(State),
    /// Already where it was asked to go: online, or offline.
    Already,
}

impl Cpus {
    /// May `cpu`, of `count` CPUs, `online` of them now, be taken
    /// offline? A pinned thread is the scheduler's refusal, after this.
    pub fn check_offline(&self, cpu: u64, count: usize, online: &CpuSet) -> Result<usize, Refused> {
        let cpu = usize::try_from(cpu).ok().filter(|&cpu| cpu < count.min(MAX_CPUS)).ok_or(Refused::NoSuchCpu)?;
        if cpu == 0 {
            return Err(Refused::KeepsTime);
        }
        match self.state(cpu) {
            State::Online => {}
            State::Off | State::Idling => return Err(Refused::Already),
            other => return Err(Refused::MidChange(other)),
        }
        if online.without(cpu).is_empty() {
            return Err(Refused::LastOnline);
        }
        Ok(cpu)
    }

    /// May `cpu`, of `count`, be brought back?
    pub fn check_online(&self, cpu: u64, count: usize) -> Result<usize, Refused> {
        let cpu = usize::try_from(cpu).ok().filter(|&cpu| cpu < count.min(MAX_CPUS)).ok_or(Refused::NoSuchCpu)?;
        match self.state(cpu) {
            State::Off | State::Idling => Ok(cpu),
            State::Online => Err(Refused::Already),
            other => Err(Refused::MidChange(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cpu_goes_off_and_comes_back_one_step_at_a_time() {
        let cpus = Cpus::new();
        assert_eq!(cpus.begin_offline(2), Ok(()));
        assert_eq!(cpus.begin_offline(2), Err(Busy(State::Leaving)), "taken offline twice at once");
        assert_eq!(cpus.begin_online(2), Err(Busy(State::Leaving)), "brought back while still leaving");
        assert!(!cpus.off_wanted(2), "asked to switch off before it was drained");
        assert_eq!(cpus.ask_power_off(2), Ok(()));
        assert!(cpus.off_wanted(2));
        assert_eq!(cpus.going_off(2), Ok(()));
        assert_eq!(cpus.going_off(2), Err(Busy(State::Off)));
        assert!(!cpus.off_wanted(2), "asked again once off");
        assert_eq!(cpus.begin_online(2), Ok(State::Off), "must be started again");
        assert_eq!(cpus.begin_online(2), Err(Busy(State::Coming)));
        cpus.end_online(2, true);
        assert_eq!(cpus.state(2), State::Online);
        // Another CPU never moved.
        assert_eq!(cpus.state(1), State::Online);
    }

    #[test]
    fn a_sleep_parks_every_cpu_but_those_switched_off_and_waits_for_none_part_way() {
        let cpus = Cpus::new();
        // CPU 2 switched off, CPU 3 idling offline (refused).
        cpus.begin_offline(2).unwrap();
        cpus.ask_power_off(2).unwrap();
        cpus.going_off(2).unwrap();
        cpus.begin_offline(3).unwrap();
        cpus.keep_idling(3).unwrap();
        let (park, off) = cpus.to_park(3).unwrap();
        assert_eq!(off, 1);
        assert!(park.contains(1) && park.contains(3), "a CPU that is on is parked, offline or not");
        assert!(!park.contains(2), "a CPU switched off was parked - and would be woken after");
        assert!(!park.contains(0), "the boot CPU parks no one but the others");
        // CPU 1 on its way off, then being started: refused.
        cpus.begin_offline(1).unwrap();
        assert!(cpus.to_park(3).is_ok(), "leaving: still on, still answering");
        cpus.ask_power_off(1).unwrap();
        assert_eq!(cpus.to_park(3), Err(State::PoweringOff));
        cpus.going_off(1).unwrap();
        assert_eq!(cpus.to_park(3).map(|(_, off)| off), Ok(2));
        cpus.begin_online(1).unwrap();
        assert_eq!(cpus.to_park(3), Err(State::Coming));
        cpus.end_online(1, true);
        assert_eq!(cpus.to_park(0), Ok((CpuSet::EMPTY, 0)), "one CPU: nothing to park");
    }

    #[test]
    fn a_refusal_leaves_it_idling_and_answering() {
        let cpus = Cpus::new();
        cpus.begin_offline(3).unwrap();
        cpus.ask_power_off(3).unwrap();
        cpus.going_off(3).unwrap();
        assert!(cpus.off().contains(3));
        cpus.refused(3); // DENIED, or NOT_SUPPORTED
        assert_eq!(cpus.state(3), State::Idling);
        assert!(!cpus.off().contains(3), "a CPU that is on answers");
        assert_eq!(cpus.begin_online(3), Ok(State::Idling), "nothing to start: it is on");
        cpus.end_online(3, true);
        // Refused before it masked anything (no CPU_OFF at all).
        cpus.begin_offline(3).unwrap();
        cpus.ask_power_off(3).unwrap();
        cpus.refused(3);
        assert_eq!(cpus.state(3), State::Idling);
        // The PC: no way to switch it off; and a scheduler's refusal.
        let cpus = Cpus::new();
        cpus.begin_offline(1).unwrap();
        cpus.keep_idling(1).unwrap();
        assert_eq!(cpus.state(1), State::Idling);
        cpus.begin_offline(2).unwrap();
        cpus.abort_offline(2);
        assert_eq!(cpus.state(2), State::Online);
        // One that would not start again stays off.
        cpus.begin_offline(5).unwrap();
        cpus.ask_power_off(5).unwrap();
        cpus.going_off(5).unwrap();
        assert_eq!(cpus.begin_online(5), Ok(State::Off));
        cpus.end_online(5, false);
        assert_eq!(cpus.state(5), State::Off);
        assert!(cpus.off().contains(5));
    }

    /// `answering` is the candidates less `off()`, whatever the mix -
    /// it reads only the candidates' states (sched-32).
    #[test]
    fn only_the_ones_switched_off_are_left_out() {
        let cpus = Cpus::new();
        for cpu in [3, 64, 200] {
            cpus.begin_offline(cpu).unwrap();
            cpus.ask_power_off(cpu).unwrap();
            cpus.going_off(cpu).unwrap();
        }
        cpus.begin_offline(5).unwrap();
        cpus.keep_idling(5).unwrap(); // idling: it answers
        let mut candidates = CpuSet::EMPTY;
        for cpu in [0, 3, 5, 63, 64, 65, 200, MAX_CPUS - 1] {
            candidates.insert(cpu);
        }
        let answering = cpus.answering(candidates);
        assert_eq!(answering, candidates.difference(&cpus.off()));
        assert_eq!(answering.iter().collect::<alloc::vec::Vec<_>>(), [0, 5, 63, 65, MAX_CPUS - 1]);
        assert!(cpus.answering(CpuSet::EMPTY).is_empty());
        assert_eq!(cpus.to_ask(candidates, 0), answering.without(0));
    }

    #[test]
    fn a_programs_request_is_checked_before_anything_is_tried() {
        let cpus = Cpus::new();
        let four = CpuSet::first(4);
        assert_eq!(cpus.check_offline(2, 4, &four), Ok(2));
        // Out of range: past the CPUs there are, past MAX_CPUS, past usize.
        assert_eq!(cpus.check_offline(4, 4, &four), Err(Refused::NoSuchCpu));
        assert_eq!(cpus.check_offline(MAX_CPUS as u64, MAX_CPUS + 8, &four), Err(Refused::NoSuchCpu));
        assert_eq!(cpus.check_offline(u64::MAX, 4, &four), Err(Refused::NoSuchCpu));
        assert_eq!(cpus.check_online(9, 4), Err(Refused::NoSuchCpu));
        // CPU 0.
        assert_eq!(cpus.check_offline(0, 4, &four), Err(Refused::KeepsTime));
        // The last CPU online (were CPU 0 ever not, as a machine whose
        // other CPUs are all gone sees it from CPU 1's side).
        assert_eq!(cpus.check_offline(1, 2, &CpuSet::one(1)), Err(Refused::LastOnline));
        // Mid-change, both ways, and already there.
        cpus.begin_offline(2).unwrap();
        assert_eq!(cpus.check_offline(2, 4, &four), Err(Refused::MidChange(State::Leaving)));
        assert_eq!(cpus.check_online(2, 4), Err(Refused::MidChange(State::Leaving)));
        cpus.ask_power_off(2).unwrap();
        assert_eq!(cpus.check_offline(2, 4, &four), Err(Refused::MidChange(State::PoweringOff)));
        cpus.going_off(2).unwrap();
        assert_eq!(cpus.check_offline(2, 4, &four.without(2)), Err(Refused::Already));
        assert_eq!(cpus.check_online(2, 4), Ok(2));
        cpus.begin_online(2).unwrap();
        assert_eq!(cpus.check_online(2, 4), Err(Refused::MidChange(State::Coming)));
        assert_eq!(cpus.check_offline(2, 4, &four), Err(Refused::MidChange(State::Coming)));
        cpus.end_online(2, true);
        assert_eq!(cpus.check_online(2, 4), Err(Refused::Already));
        assert_eq!(cpus.check_online(0, 4), Err(Refused::Already));
    }

    #[test]
    fn a_shootdown_waits_for_no_cpu_that_is_off() {
        let cpus = Cpus::new();
        let running = CpuSet::first(4);
        assert_eq!(cpus.to_ask(running, 0), CpuSet::first(4).without(0));
        cpus.begin_offline(2).unwrap();
        cpus.ask_power_off(2).unwrap();
        // Asked, not yet off: it still answers, so it is still asked.
        assert!(cpus.to_ask(running, 0).contains(2));
        cpus.going_off(2).unwrap();
        let asked = cpus.to_ask(running, 0);
        assert!(!asked.contains(2), "a CPU switched off is waited for: {asked:?}");
        assert!(asked.contains(1) && asked.contains(3) && !asked.contains(0));
        // From the CPU being asked about itself, or one not running.
        assert_eq!(cpus.to_ask(CpuSet::one(2), 1), CpuSet::EMPTY);
        // Idling offline (the PC, a refusal): asked, and answers.
        cpus.refused(2);
        assert!(cpus.to_ask(running, 0).contains(2));
        // Past the last CPU: nothing, no panic.
        assert_eq!(cpus.state(MAX_CPUS), State::Online);
        assert!(cpus.begin_offline(MAX_CPUS).is_err());
    }
}
