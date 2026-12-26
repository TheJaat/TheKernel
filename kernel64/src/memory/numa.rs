//! Which NUMA nodes a CPU takes its frames from, in order (K256).
//!
//! The frame allocator keeps each node's free blocks apart
//! (`frame::FrameAllocator::set_zones`) and takes from a list of nodes
//! in turn (`allocate_near`). This is that list for each CPU: its own
//! node first, then the other nodes nearest first, by ACPI's SLIT or
//! the device tree's distance map. Told once at boot, read on every
//! refill of a CPU's frames - so lock-free: atomics, written before the
//! node is turned on, a row ended by `NONE`.

use core::sync::atomic::{AtomicBool, AtomicU8, Ordering::SeqCst};

use super::frame::NODES;
use crate::smp::MAX_CPUS;

/// No node: a CPU not told one, the end of a list.
pub const NONE: u8 = u8::MAX;

pub struct NodeLists {
    /// Each CPU's node, NONE if not told.
    cpu_node: [AtomicU8; MAX_CPUS],
    /// For each node, the others nearest first, NONE after the last.
    nearer: [[AtomicU8; NODES]; NODES],
    /// Whether the machine has more than one node with memory: without,
    /// every list is empty and the allocator takes the lowest block as
    /// it always did.
    on: AtomicBool,
}

impl NodeLists {
    pub const fn new() -> NodeLists {
        NodeLists {
            cpu_node: [const { AtomicU8::new(NONE) }; MAX_CPUS],
            nearer: [const { [const { AtomicU8::new(NONE) }; NODES] }; NODES],
            on: AtomicBool::new(false),
        }
    }

    /// CPU `cpu` is on node `node`. A CPU past the table, or a node
    /// past the allocator's, is left on none.
    pub fn set_cpu(&self, cpu: usize, node: u32) {
        if let (Some(slot), true) = (self.cpu_node.get(cpu), (node as usize) < NODES) {
            slot.store(node as u8, SeqCst);
        }
    }

    /// The node of CPU `cpu`, if it was told one.
    pub fn cpu_node(&self, cpu: usize) -> Option<usize> {
        let node = self.cpu_node.get(cpu)?.load(SeqCst);
        (node != NONE).then_some(usize::from(node))
    }

    /// The nodes nearest `node`, nearest first (`topology::Slit::
    /// nearest_first`'s list). `node` itself, nodes past the table and
    /// a node listed again are left out. Written front to back over a
    /// row ended early, so a reader meanwhile sees a shorter list.
    pub fn set_nearer(&self, node: u32, nearer: &[u32]) {
        let Some(row) = self.nearer.get(node as usize) else { return };
        let mut kept = [NONE; NODES];
        let mut count = 0;
        for &n in nearer {
            if (n as usize) < NODES && n != node && !kept[..count].contains(&(n as u8)) && count < NODES - 1 {
                kept[count] = n as u8;
                count += 1;
            }
        }
        row[0].store(NONE, SeqCst);
        for rank in (0..NODES).rev() {
            if rank != 0 {
                row[rank].store(kept[rank], SeqCst);
            }
        }
        row[0].store(kept[0], SeqCst);
    }

    /// Turns the lists on (or off): after the CPUs' nodes and the
    /// distances are told, and the allocator's zones set.
    pub fn turn_on(&self, on: bool) {
        self.on.store(on, SeqCst);
    }

    pub fn is_on(&self) -> bool {
        self.on.load(SeqCst)
    }

    /// The nodes CPU `cpu` takes frames from, in order, into `out`:
    /// its own, then the others nearest first. Empty when off, or for a
    /// CPU told no node - the allocator then takes from anywhere.
    pub fn for_cpu<'a>(&self, cpu: usize, out: &'a mut [u8; NODES]) -> &'a [u8] {
        match self.cpu_node(cpu) {
            Some(node) if self.is_on() => self.for_node(node, out),
            _ => &out[..0],
        }
    }

    /// The nodes to take frames from for node `node`'s sake: `node`,
    /// then its nearer nodes. Empty when off or for a node past the table.
    pub fn for_node<'a>(&self, node: usize, out: &'a mut [u8; NODES]) -> &'a [u8] {
        if node >= NODES || !self.is_on() {
            return &out[..0];
        }
        out[0] = node as u8;
        let mut count = 1;
        for slot in &self.nearer[node] {
            let n = slot.load(SeqCst);
            if n == NONE || count == NODES {
                break;
            }
            out[count] = n;
            count += 1;
        }
        &out[..count]
    }
}

impl Default for NodeLists {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cpu_takes_from_its_node_then_the_nearest() {
        let lists = NodeLists::new();
        // A ring of four (slit-1's): 0 next to 1 and 3, 2 across.
        lists.set_nearer(0, &[1, 3, 2]);
        lists.set_nearer(1, &[0, 2, 3]);
        lists.set_nearer(2, &[1, 3, 0]);
        lists.set_nearer(3, &[2, 0, 1]);
        for cpu in 0..8 {
            lists.set_cpu(cpu, (cpu / 2) as u32);
        }
        let mut out = [0; NODES];
        assert_eq!(lists.for_cpu(0, &mut out), &[] as &[u8], "off until turned on");
        lists.turn_on(true);
        assert_eq!(lists.for_cpu(0, &mut out), &[0, 1, 3, 2]);
        assert_eq!(lists.for_cpu(5, &mut out), &[2, 1, 3, 0]);
        assert_eq!(lists.for_cpu(7, &mut out), &[3, 2, 0, 1]);
        assert_eq!(lists.for_cpu(8, &mut out), &[] as &[u8], "a CPU told no node takes from anywhere");
        assert_eq!(lists.for_cpu(MAX_CPUS + 1, &mut out), &[] as &[u8]);
        assert_eq!(lists.cpu_node(6), Some(3));
        lists.turn_on(false);
        assert_eq!(lists.for_cpu(5, &mut out), &[] as &[u8]);
    }

    #[test]
    fn lists_are_cleaned_and_cut() {
        let lists = NodeLists::new();
        lists.turn_on(true);
        let mut out = [0; NODES];
        // No distances: the node alone, then anywhere.
        lists.set_cpu(0, 4);
        assert_eq!(lists.for_cpu(0, &mut out), &[4]);
        // Itself, a node past the table and one twice are left out.
        lists.set_nearer(4, &[4, 2, NODES as u32, 2, 7]);
        assert_eq!(lists.for_cpu(0, &mut out), &[4, 2, 7]);
        // Told again, shorter: the old tail goes.
        lists.set_nearer(4, &[9]);
        assert_eq!(lists.for_cpu(0, &mut out), &[4, 9]);
        // Every node: at most NODES in all.
        let all: Vec<u32> = (0..40).collect();
        lists.set_nearer(4, &all);
        let got = lists.for_cpu(0, &mut out).to_vec();
        assert_eq!(got.len(), NODES);
        assert_eq!(got[0], 4);
        assert!(!got[1..].contains(&4));
        // A node past the table is told nothing, and a CPU on one is on none.
        lists.set_nearer(NODES as u32, &[1, 2]);
        lists.set_cpu(1, NODES as u32);
        assert_eq!(lists.cpu_node(1), None);
        assert_eq!(lists.for_node(NODES, &mut out), &[] as &[u8]);
    }
}
