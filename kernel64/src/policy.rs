//! Scheduling policies to come: budgets (K97), classes and fair shares
//! (K99), shares between groups (K100) - as pure bookkeeping, tested
//! on the host, not yet used by `sched`.
//!
//! Today's scheduler (`sched`) has strict priorities: a busy important
//! thread leaves nothing for the rest, and every thread of the same
//! priority gets the same share, whatever process it is in. These are
//! the rules meant to replace that, written and tested first on their
//! own: `sched` is lock-free in places (K193, K194), and changing what
//! it orders its queues by is a step of its own (TheTaaJ journal entry
//! 254, "sched-contexts", says what is left).
//!
//! - **A budget** (`Budget`, K97): so much CPU time in each period - 2
//!   ms in 10, say. A thread on it runs while the budget lasts, then
//!   waits for the next period. A real-time thread that never blocks
//!   can then take no more than its budget: the rest of the machine
//!   still runs. Scheduling contexts, K97's capabilities, each carry
//!   one.
//! - **Classes** (`Class`, K99): real-time first, by fixed priority but
//!   only within its budget; then normal threads, by fair share; then
//!   background, only when nothing else wants the CPU (`Runqueue`).
//! - **Fair shares** (`Fair`, K99): EEVDF, as Linux has had since 6.6.
//!   Each thread has a weight (from its nice value) and a virtual run
//!   time that grows more slowly the heavier it is. Of the threads not
//!   ahead of the average, the one whose slice ends first in virtual
//!   time runs. Over time each gets CPU in proportion to its weight.
//! - **Groups** (`Groups`, K100): the same between groups - processes,
//!   or users - and then between the group's threads. A process with
//!   ten threads gets what a process with one does.

use alloc::vec::Vec;

/// Linux's weights for nice -20 to 19 (`sched_prio_to_weight`): each
/// step is about 1.25 times the next, so one nice level apart is about
/// 10% more CPU. Nice 0 is 1024.
pub const WEIGHTS: [u32; 40] = [
    88761, 71755, 56483, 46273, 36291, 29154, 23254, 18705, 14949, 11916, 9548, 7620, 6100, 4904, 3906, 3121, 2501, 1991,
    1586, 1277, 1024, 820, 655, 526, 423, 335, 272, 215, 172, 137, 110, 87, 70, 56, 45, 36, 29, 23, 18, 15,
];
pub const NICE_0: u32 = 1024;

/// The weight of a nice value, -20 to 19 (clamped).
pub fn weight(nice: i8) -> u32 {
    WEIGHTS[(nice.clamp(-20, 19) + 20) as usize]
}

/// So much time in each period (K97). Times are in any unit, the same
/// for all: nanoseconds, say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Budget {
    pub capacity: u64,
    pub period: u64,
    remaining: u64,
    /// When the next period begins, and `remaining` is `capacity` again.
    refill_at: u64,
    /// Time charged past what was left: paid first from the next
    /// periods. The kernel finds a budget spent only at a tick or a
    /// switch, so a thread runs on a little past it; owed, that time is
    /// waited out after, and over many periods the thread gets exactly
    /// its share (and a server charged to its client's budget, K98,
    /// leaves the client owing).
    owed: u64,
}

impl Budget {
    /// `capacity` in each `period`, starting at `now`. A capacity of a
    /// whole period (or more) is no limit.
    pub fn new(capacity: u64, period: u64, now: u64) -> Budget {
        assert!(period > 0, "a budget's period must be longer than nothing");
        let capacity = capacity.min(period);
        Budget { capacity, period, remaining: capacity, refill_at: now + period, owed: 0 }
    }

    /// Brings the budget to `now`: a period that has begun since fills
    /// it again. Never more than `capacity`: time not used in an earlier
    /// period is gone, so a thread that slept cannot come back with a
    /// burst of saved-up time.
    fn catch_up(&mut self, now: u64) {
        if now >= self.refill_at {
            let periods = (now - self.refill_at) / self.period + 1;
            self.refill_at += periods * self.period;
            // Each period's capacity pays what is owed first.
            let paid = periods.saturating_mul(self.capacity);
            let debt = self.owed.min(paid);
            self.owed -= debt;
            self.remaining = (paid - debt).min(self.capacity);
        }
    }

    /// Whether it limits anything: a capacity of a whole period does not.
    pub fn unlimited(&self) -> bool {
        self.capacity >= self.period
    }

    /// What is left of this period's budget at `now`.
    pub fn remaining(&mut self, now: u64) -> u64 {
        self.catch_up(now);
        self.remaining
    }

    /// `used` was spent, up to `now`. True while some is left.
    pub fn charge(&mut self, now: u64, used: u64) -> bool {
        self.catch_up(now);
        if used > self.remaining {
            self.owed = self.owed.saturating_add(used - self.remaining);
            self.remaining = 0;
        } else {
            self.remaining -= used;
        }
        self.remaining > 0
    }

    /// Spent: until when it must wait. None while some is left.
    pub fn throttled_until(&mut self, now: u64) -> Option<u64> {
        self.catch_up(now);
        if self.remaining > 0 {
            return None;
        }
        // Owing: until the period whose refill pays it off and leaves
        // something.
        let periods = self.owed / self.capacity.max(1);
        Some(self.refill_at + periods * self.period)
    }
}

/// A scheduling context (K97): a priority and a budget, which threads
/// run on. The kernel keeps it behind a handle - made by whoever may
/// give that priority (its ceiling), handed out over channels, and
/// taken on by a thread for itself (`SCHED_CONTEXT_BIND`). Every thread
/// on it, and every server while it serves one of them (K98), is
/// charged to the one budget.
///
/// Its lock is taken by a timer interrupt (the charge at a tick): the
/// kernel takes it only with interrupts off.
pub struct SchedContext {
    pub priority: i8,
    budget: crate::sync::SpinLock<Budget>,
}

impl SchedContext {
    pub fn new(priority: i8, capacity: u64, period: u64, now: u64) -> SchedContext {
        SchedContext { priority, budget: crate::sync::SpinLock::new(Budget::new(capacity, period, now)) }
    }

    /// `used` was run on it, up to `now`.
    pub fn charge(&self, now: u64, used: u64) {
        let mut budget = self.budget.lock();
        if !budget.unlimited() {
            budget.charge(now, used);
        }
    }

    /// Spent at `now`: until when its threads must wait. None while some
    /// is left, or if it is unlimited.
    pub fn throttled_until(&self, now: u64) -> Option<u64> {
        let mut budget = self.budget.lock();
        if budget.unlimited() { None } else { budget.throttled_until(now) }
    }

    /// Its capacity and period.
    pub fn limits(&self) -> (u64, u64) {
        let budget = self.budget.lock();
        (budget.capacity, budget.period)
    }
}

/// One thread (or group) in a fair queue.
#[derive(Clone, Copy, Debug)]
struct Entity {
    id: u64,
    weight: u32,
    /// Virtual run time: real time run times NICE_0 / weight.
    vruntime: u64,
    /// When its slice ends, in virtual time.
    deadline: u64,
}

/// EEVDF: earliest eligible virtual deadline first (K99).
pub struct Fair {
    entities: Vec<Entity>,
    /// A slice, in real time: how long a thread of nice 0 runs before
    /// another may be chosen.
    slice: u64,
    /// Where the queue's virtual time was when it last emptied, or at
    /// the last change: so that a thread joining an empty queue starts
    /// where the others left off, not at 0.
    floor: u64,
}

impl Fair {
    pub fn new(slice: u64) -> Fair {
        Fair { entities: Vec::new(), slice, floor: 0 }
    }

    pub fn len(&self) -> usize {
        self.entities.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }

    /// A slice in virtual time, for `weight`: heavier, shorter.
    fn virtual_slice(&self, weight: u32) -> u64 {
        self.slice * u64::from(NICE_0) / u64::from(weight)
    }

    /// The weighted average of the virtual run times: the queue's "now"
    /// in virtual time. A thread at or below it has had no more than
    /// its share: it is *eligible*. (Computed from the smallest, so the
    /// sums stay small.)
    pub fn average(&self) -> u64 {
        let Some(base) = self.entities.iter().map(|e| e.vruntime).min() else { return self.floor };
        let (mut sum, mut weights) = (0u128, 0u128);
        for e in &self.entities {
            sum += u128::from(e.vruntime - base) * u128::from(e.weight);
            weights += u128::from(e.weight);
        }
        base + (sum / weights) as u64
    }

    /// A thread joins with `weight`: at the average, owing nothing and
    /// owed nothing (zero lag), its first slice ahead of it.
    pub fn add(&mut self, id: u64, weight: u32) {
        assert!(weight > 0 && !self.entities.iter().any(|e| e.id == id), "thread {id} added twice, or with no weight");
        let vruntime = self.average();
        let deadline = vruntime + self.virtual_slice(weight);
        self.entities.push(Entity { id, weight, vruntime, deadline });
    }

    /// A thread leaves (blocks, ends). Its place is forgotten: when it
    /// comes back, it comes back at the average.
    pub fn remove(&mut self, id: u64) -> bool {
        let Some(at) = self.entities.iter().position(|e| e.id == id) else { return false };
        // Where the queue's time is, kept for whoever joins it empty.
        self.floor = self.floor.max(self.average());
        self.entities.swap_remove(at);
        true
    }

    /// Which to run: of the eligible (at or below the average), the one
    /// whose deadline is first; of equal deadlines, the lowest number.
    pub fn pick(&self) -> Option<u64> {
        let average = self.average();
        self.entities
            .iter()
            .filter(|e| e.vruntime <= average)
            .min_by_key(|e| (e.deadline, e.id))
            .map(|e| e.id)
    }

    /// `id` ran for `time`: its virtual time moves on by time scaled by
    /// its weight, and past its deadline it gets the next slice.
    pub fn charge(&mut self, id: u64, time: u64) {
        let slice = self.slice;
        let Some(e) = self.entities.iter_mut().find(|e| e.id == id) else { return };
        e.vruntime += time * u64::from(NICE_0) / u64::from(e.weight);
        while e.vruntime >= e.deadline {
            e.deadline += slice * u64::from(NICE_0) / u64::from(e.weight);
        }
    }

    /// A thread's new weight (its nice value changed).
    pub fn reweigh(&mut self, id: u64, weight: u32) {
        if let Some(e) = self.entities.iter_mut().find(|e| e.id == id) {
            e.weight = weight.max(1);
        }
    }
}

/// Shares between groups first, then between each group's threads
/// (K100): two levels of `Fair`.
pub struct Groups {
    groups: Fair,
    members: Vec<(u64, Fair)>,
    slice: u64,
}

impl Groups {
    pub fn new(slice: u64) -> Groups {
        Groups { groups: Fair::new(slice), members: Vec::new(), slice }
    }

    fn group(&mut self, group: u64) -> &mut Fair {
        let at = match self.members.iter().position(|(g, _)| *g == group) {
            Some(at) => at,
            None => {
                self.members.push((group, Fair::new(self.slice)));
                self.members.len() - 1
            }
        };
        &mut self.members[at].1
    }

    /// Thread `id` of `group` becomes runnable. A group with a thread
    /// runnable takes part, with the group's weight - whatever its
    /// number of threads.
    pub fn add(&mut self, group: u64, group_weight: u32, id: u64, weight: u32) {
        let members = self.group(group);
        let first = members.is_empty();
        members.add(id, weight);
        if first {
            self.groups.add(group, group_weight);
        }
    }

    pub fn remove(&mut self, group: u64, id: u64) {
        let members = self.group(group);
        members.remove(id);
        if members.is_empty() {
            self.groups.remove(group);
        }
    }

    /// The group chosen, then its thread: (group, thread).
    pub fn pick(&self) -> Option<(u64, u64)> {
        let group = self.groups.pick()?;
        let (_, members) = self.members.iter().find(|(g, _)| *g == group)?;
        Some((group, members.pick()?))
    }

    /// Both levels are charged.
    pub fn charge(&mut self, group: u64, id: u64, time: u64) {
        self.groups.charge(group, time);
        self.group(group).charge(id, time);
    }
}

/// A thread's class (K99), in the order they are served.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// By fixed priority (-20 the first), within its budget.
    RealTime(i8),
    /// A fair share, by its nice value's weight.
    Normal(i8),
    /// Only when nothing else wants the CPU.
    Background,
}

/// One CPU's threads in all three classes.
pub struct Runqueue {
    /// (priority, thread, budget), in the order they joined.
    realtime: Vec<(i8, u64, Budget)>,
    normal: Fair,
    background: Vec<u64>,
}

impl Runqueue {
    pub fn new(slice: u64) -> Runqueue {
        Runqueue { realtime: Vec::new(), normal: Fair::new(slice), background: Vec::new() }
    }

    /// A thread becomes runnable. A real-time thread brings its budget.
    pub fn add(&mut self, id: u64, class: Class, budget: Option<Budget>) {
        match class {
            Class::RealTime(priority) => {
                let budget = budget.expect("a real-time thread runs on a budget");
                self.realtime.push((priority, id, budget));
            }
            Class::Normal(nice) => self.normal.add(id, weight(nice)),
            Class::Background => self.background.push(id),
        }
    }

    pub fn remove(&mut self, id: u64) {
        self.realtime.retain(|r| r.1 != id);
        self.normal.remove(id);
        self.background.retain(|&b| b != id);
    }

    /// What runs at `now`: the most important real-time thread with
    /// budget left (the first of equals); else the fair share's choice;
    /// else the first background thread.
    pub fn pick(&mut self, now: u64) -> Option<u64> {
        let mut best: Option<(i8, usize)> = None;
        for (n, (priority, _, budget)) in self.realtime.iter_mut().enumerate() {
            if budget.remaining(now) > 0 && best.is_none_or(|(p, _)| *priority < p) {
                best = Some((*priority, n));
            }
        }
        if let Some((_, n)) = best {
            return Some(self.realtime[n].1);
        }
        self.normal.pick().or_else(|| self.background.first().copied())
    }

    /// `id` ran for `time`, up to `now`. A background thread goes to the
    /// back of its line.
    pub fn charge(&mut self, id: u64, now: u64, time: u64) {
        if let Some(r) = self.realtime.iter_mut().find(|r| r.1 == id) {
            r.2.charge(now, time);
        } else if self.background.first() == Some(&id) {
            self.background.rotate_left(1);
        } else {
            self.normal.charge(id, time);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// K97: time charged past a budget is owed, and waited out - so a
    /// thread found spent only at the next tick still gets its share.
    #[test]
    fn time_run_past_a_budget_is_owed_and_waited_out() {
        // 2 in each 10, charged 10 at once (a whole tick, say).
        let mut b = Budget::new(2, 10, 0);
        assert!(!b.charge(0, 10));
        // 8 owed: the next four periods' 2 each pay it.
        assert_eq!(b.throttled_until(0), Some(50));
        assert_eq!(b.throttled_until(49), Some(50));
        assert_eq!(b.remaining(50), 2, "paid off, with a whole period's to run on");
        // Run on and charged 1, then 2: owes 1 - paid by the next period.
        assert!(b.charge(51, 1));
        assert!(!b.charge(52, 2));
        assert_eq!(b.throttled_until(55), Some(60), "60's refill pays the 1 owed and leaves 1");
        assert_eq!(b.remaining(60), 1);
        // Over long: 2 in 10, however it is charged.
        let mut b = Budget::new(2, 10, 0);
        let (mut now, mut ran) = (0, 0);
        while now < 10_000 {
            match b.throttled_until(now) {
                Some(until) => now = until,
                None => {
                    b.charge(now + 5, 5); // found spent only after 5
                    ran += 5;
                    now += 5;
                }
            }
        }
        assert!((1_950..=2_050).contains(&ran), "ran {ran} of 10000 on a budget of 2 in 10");
        let unlimited = Budget::new(10, 10, 0);
        assert!(unlimited.unlimited());
    }

    /// Runs `queue` for `ticks` slices of `tick`, charging whoever is
    /// picked: how long each ran.
    fn run_fair(queue: &mut Fair, ticks: u64, tick: u64) -> HashMap<u64, u64> {
        let mut ran = HashMap::new();
        for _ in 0..ticks {
            let id = queue.pick().expect("nobody to run");
            queue.charge(id, tick);
            *ran.entry(id).or_insert(0) += tick;
        }
        ran
    }

    #[test]
    fn a_budget_allows_its_capacity_in_each_period_and_saves_nothing() {
        let mut b = Budget::new(2, 10, 0);
        assert!(b.charge(0, 1));
        assert!(!b.charge(1, 1), "2 of 2 used");
        assert_eq!(b.throttled_until(1), Some(10));
        assert_eq!(b.remaining(9), 0);
        assert_eq!(b.remaining(10), 2, "a new period");
        // Asleep for many periods: still only one period's worth.
        assert_eq!(b.remaining(1_000), 2);
        assert_eq!(b.throttled_until(1_000), None);
        // More than a period is no limit at all.
        let mut free = Budget::new(50, 10, 0);
        assert_eq!(free.capacity, 10);
        assert!(free.charge(0, 9));
    }

    #[test]
    fn fair_shares_follow_the_weights() {
        let mut q = Fair::new(3);
        q.add(1, weight(0));
        q.add(2, weight(0));
        q.add(3, weight(5)); // about a third of nice 0's weight
        let ran = run_fair(&mut q, 30_000, 1);
        let (a, b, c) = (ran[&1] as f64, ran[&2] as f64, ran[&3] as f64);
        assert!((a / b - 1.0).abs() < 0.01, "equal weights, equal shares: {a} {b}");
        let expected = f64::from(weight(0)) / f64::from(weight(5));
        assert!((a / c / expected - 1.0).abs() < 0.02, "shares in proportion to the weights: {a} {c}, {expected}");
    }

    #[test]
    fn a_thread_that_joins_late_neither_starves_nor_catches_up() {
        let mut q = Fair::new(3);
        q.add(1, NICE_0);
        run_fair(&mut q, 10_000, 1);
        // Joining at the average: it is not owed the 10000 it missed.
        q.add(2, NICE_0);
        let ran = run_fair(&mut q, 1_000, 1);
        assert!((ran[&1] as i64 - ran[&2] as i64).abs() <= 6, "from now on, half each: {ran:?}");
    }

    #[test]
    fn nobody_waits_much_more_than_the_others_slices() {
        let mut q = Fair::new(3);
        for id in 1..=5 {
            q.add(id, NICE_0);
        }
        let mut last = HashMap::new();
        for t in 0..10_000u64 {
            let id = q.pick().unwrap();
            if let Some(&before) = last.get(&id) {
                assert!(t - before <= 4 * 3 + 1, "thread {id} waited {} ticks", t - before);
            }
            last.insert(id, t);
            q.charge(id, 1);
        }
    }

    #[test]
    fn a_group_s_share_is_split_among_its_threads() {
        let mut g = Groups::new(3);
        g.add(100, NICE_0, 1, NICE_0); // one thread in group 100
        for id in 2..=5 {
            g.add(200, NICE_0, id, NICE_0); // four in group 200
        }
        let mut ran: HashMap<u64, u64> = HashMap::new();
        for _ in 0..40_000 {
            let (group, id) = g.pick().unwrap();
            g.charge(group, id, 1);
            *ran.entry(id).or_insert(0) += 1;
        }
        let alone = ran[&1] as f64;
        let others: f64 = (2..=5).map(|id| ran[&id] as f64).sum();
        assert!((alone / others - 1.0).abs() < 0.01, "half the CPU for each group: {alone} {others}");
        for id in 2..=5 {
            assert!((ran[&id] as f64 / (others / 4.0) - 1.0).abs() < 0.02, "a quarter of the group's half each");
        }
        // A group whose last thread leaves takes no more part.
        g.remove(100, 1);
        for _ in 0..100 {
            assert_eq!(g.pick().unwrap().0, 200);
            let (group, id) = g.pick().unwrap();
            g.charge(group, id, 1);
        }
    }

    #[test]
    fn real_time_first_within_its_budget_then_normal_then_background() {
        let mut q = Runqueue::new(3);
        q.add(9, Class::Background, None);
        assert_eq!(q.pick(0), Some(9), "nothing else: background runs");
        q.add(5, Class::Normal(0), None);
        q.add(6, Class::Normal(0), None);
        for now in 0..100 {
            let id = q.pick(now).unwrap();
            assert_ne!(id, 9, "background never runs while a normal thread may");
            q.charge(id, now + 1, 1);
        }
        // A real-time thread that never blocks: 2 in each 10, and no more.
        q.add(1, Class::RealTime(-5), Some(Budget::new(2, 10, 100)));
        q.add(2, Class::RealTime(-10), Some(Budget::new(3, 10, 100)));
        let mut ran: HashMap<u64, u64> = HashMap::new();
        for now in 100..1100 {
            let id = q.pick(now).unwrap();
            q.charge(id, now + 1, 1);
            *ran.entry(id).or_insert(0) += 1;
        }
        assert_eq!(ran[&2], 300, "the most important first, 3 in each 10");
        assert_eq!(ran[&1], 200, "then the next, 2 in each 10");
        assert_eq!(ran[&5] + ran[&6], 500, "the rest for the normal threads");
        assert!(!ran.contains_key(&9));
        // Gone, the normal threads leave the CPU to background.
        q.remove(5);
        q.remove(6);
        q.remove(1);
        q.remove(2);
        assert_eq!(q.pick(2000), Some(9));
    }
}
