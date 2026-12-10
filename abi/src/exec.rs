//! The exec that keeps the pid, as libc does it (TheTaaJ J57).
//!
//! A program asks init to prepare its next self (abi::init::EXEC), then
//! becomes it (call::PROCESS_EXEC). Two rules, from the coordinator's
//! review of the design, decide the order of the steps:
//!
//! - **Close-on-exec is the swap's.** What the new program gets is
//!   handed down as copies; the caller's own handles - the ones marked
//!   close-on-exec among them - are closed by the kernel at the swap,
//!   all at once, and by nothing before it. libc closes none of them.
//! - **A failed exec leaves the caller as it was.** Every step before the
//!   swap works on copies, and each one that fails closes what it made
//!   (the copies, or the prepared record with them), so -1 comes back
//!   to a program whose descriptors, mask and memory are untouched.
//!
//! `exec` is that order, over `Steps`: libc's spawn.rs does each step
//! with the real calls; the tests below do them on a model handle table
//! that checks both rules.

/// The steps of one exec. Each consumes what the step before made: on
/// success by handing it on, on failure by closing it.
pub trait Steps {
    /// Copies of the handles the new program gets.
    type Given;
    /// The prepared next self (a handle to it).
    type Prepared;
    /// Makes the copies: never touches a handle of the caller's own.
    fn hand_down(&mut self) -> Result<Self::Given, i32>;
    /// Asks for the next self to be prepared with `given`, which goes
    /// with the request - or, if the request fails, is closed.
    fn prepare(&mut self, given: Self::Given) -> Result<Self::Prepared, i32>;
    /// PROCESS_EXEC: returns only if refused, the prepared record (and
    /// the copies in it) given up.
    fn exec(&mut self, prepared: Self::Prepared) -> i32;
}

/// An exec: the error number if it fails, with the caller as it was.
/// (On success it does not return.)
pub fn exec<S: Steps>(steps: &mut S) -> i32 {
    let given = match steps.hand_down() {
        Ok(given) => given,
        Err(code) => return code,
    };
    let prepared = match steps.prepare(given) {
        Ok(prepared) => prepared,
        Err(code) => return code,
    };
    steps.exec(prepared)
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::collections::BTreeMap;
    use std::vec::Vec;

    /// A process's handle table as the kernel keeps it, and the steps as
    /// libc does them, failing where told.
    struct Model {
        /// handle -> close-on-exec
        table: BTreeMap<u64, bool>,
        next: u64,
        /// Handles of the caller's own that a step closed (must stay
        /// empty: only the swap closes them).
        closed_by_steps: Vec<u64>,
        /// What the swap closed, and what the new program holds.
        closed_by_swap: Vec<u64>,
        new_program: Vec<u64>,
        fail_at: Option<u8>,
        /// Handles the prepared record holds (outside the table).
        held: Vec<u64>,
    }

    const ERROR: i32 = 5;

    impl Model {
        fn new(fail_at: Option<u8>) -> Model {
            // 1 standard output, 2 a file marked close-on-exec, 3 a pipe.
            let table = [(1, false), (2, true), (3, false)].into_iter().collect();
            Model { table, next: 10, closed_by_steps: Vec::new(), closed_by_swap: Vec::new(), new_program: Vec::new(), fail_at, held: Vec::new() }
        }

        fn close(&mut self, handle: u64) {
            if handle < 10 {
                self.closed_by_steps.push(handle);
            }
            self.table.remove(&handle);
        }
    }

    impl Steps for Model {
        type Given = Vec<u64>;
        type Prepared = ();

        fn hand_down(&mut self) -> Result<Vec<u64>, i32> {
            let wanted: Vec<u64> = self.table.iter().filter(|(_, &cloexec)| !cloexec).map(|(&h, _)| h).collect();
            let mut copies = Vec::new();
            for (n, _) in wanted.iter().enumerate() {
                if self.fail_at == Some(0) && n == 1 {
                    // The second copy refused: the first closed again.
                    for copy in copies {
                        self.close(copy);
                    }
                    return Err(ERROR);
                }
                let copy = self.next;
                self.next += 1;
                self.table.insert(copy, false);
                copies.push(copy);
            }
            Ok(copies)
        }

        fn prepare(&mut self, given: Vec<u64>) -> Result<(), i32> {
            // Sent with the request: out of the table either way.
            for &copy in &given {
                self.table.remove(&copy);
            }
            if self.fail_at == Some(1) {
                // init refused: the copies came back and were closed -
                // or, sent, were closed by init. Either way gone.
                return Err(ERROR);
            }
            self.held = given;
            Ok(())
        }

        fn exec(&mut self, _: ()) -> i32 {
            if self.fail_at == Some(2) {
                // Refused: the prepared record given up, its copies with it.
                self.held.clear();
                return ERROR;
            }
            // The swap: every handle of the caller's closed, at once.
            self.closed_by_swap = self.table.keys().copied().collect();
            self.table.clear();
            self.new_program = core::mem::take(&mut self.held);
            0
        }
    }

    #[test]
    fn close_on_exec_handles_are_closed_by_the_swap_not_by_libc() {
        let mut model = Model::new(None);
        assert_eq!(exec(&mut model), 0);
        assert!(model.closed_by_steps.is_empty(), "libc closed a handle of the caller's own");
        assert!(model.closed_by_swap.contains(&2), "the close-on-exec file was closed by the swap");
        assert_eq!(model.closed_by_swap, [1, 2, 3], "the swap closed all the caller's handles");
        assert_eq!(model.new_program.len(), 2, "the new program holds the copies of the two others only");
    }

    #[test]
    fn a_failed_exec_leaves_the_caller_as_it_was() {
        for step in 0..3 {
            let mut model = Model::new(Some(step));
            let before = model.table.clone();
            assert_eq!(exec(&mut model), ERROR, "step {step}");
            assert_eq!(model.table, before, "step {step}: the table as it was, no copy left");
            assert!(model.closed_by_steps.is_empty(), "step {step}");
            assert!(model.held.is_empty(), "step {step}: nothing prepared kept");
            assert!(model.closed_by_swap.is_empty() && model.new_program.is_empty(), "step {step}");
        }
    }
}
