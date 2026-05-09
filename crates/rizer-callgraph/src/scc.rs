//! Tarjan's strongly-connected-components algorithm over a
//! [`crate::ProgramCallGraph`].
//!
//! Result is in reverse topological order (leaves first). Singleton
//! SCCs are included; a non-recursive function is its own one-element
//! component. Edges traversed: local + remote within the program.

use std::collections::BTreeMap;

use rizer_symbols::FunctionRef;

use crate::ProgramCallGraph;

/// Compute SCCs of `graph`.
pub(crate) fn tarjan(graph: &ProgramCallGraph) -> Vec<Vec<FunctionRef>> {
    // Collect all nodes in deterministic order.
    let nodes: Vec<FunctionRef> = graph.all_defined().cloned().collect();
    let index_of: BTreeMap<FunctionRef, usize> = nodes
        .iter()
        .cloned()
        .enumerate()
        .map(|(i, f)| (f, i))
        .collect();

    let mut state = TarjanState {
        nodes: &nodes,
        index_of: &index_of,
        graph,
        index_counter: 0,
        index: vec![None; nodes.len()],
        lowlink: vec![0; nodes.len()],
        on_stack: vec![false; nodes.len()],
        stack: Vec::new(),
        sccs: Vec::new(),
    };

    for v in 0..nodes.len() {
        if state.index[v].is_none() {
            state.strongconnect(v);
        }
    }

    state.sccs
}

struct TarjanState<'a> {
    nodes: &'a [FunctionRef],
    index_of: &'a BTreeMap<FunctionRef, usize>,
    graph: &'a ProgramCallGraph,
    index_counter: usize,
    index: Vec<Option<usize>>,
    lowlink: Vec<usize>,
    on_stack: Vec<bool>,
    stack: Vec<usize>,
    sccs: Vec<Vec<FunctionRef>>,
}

impl TarjanState<'_> {
    fn strongconnect(&mut self, v: usize) {
        self.index[v] = Some(self.index_counter);
        self.lowlink[v] = self.index_counter;
        self.index_counter += 1;
        self.stack.push(v);
        self.on_stack[v] = true;

        // Successors: program-level direct callees (edges into the
        // program; unresolved remotes are ignored).
        let v_ref = &self.nodes[v];
        let successors: Vec<usize> = self
            .graph
            .direct_callees(v_ref)
            .filter_map(|callee| self.index_of.get(callee).copied())
            .collect();

        for w in successors {
            if self.index[w].is_none() {
                self.strongconnect(w);
                if self.lowlink[w] < self.lowlink[v] {
                    self.lowlink[v] = self.lowlink[w];
                }
            } else if self.on_stack[w] {
                let w_index = self.index[w].expect("on_stack implies indexed");
                if w_index < self.lowlink[v] {
                    self.lowlink[v] = w_index;
                }
            }
        }

        if self.lowlink[v] == self.index[v].expect("v indexed by now") {
            let mut component: Vec<FunctionRef> = Vec::new();
            loop {
                let w = self.stack.pop().expect("non-empty stack at scc root");
                self.on_stack[w] = false;
                component.push(self.nodes[w].clone());
                if w == v {
                    break;
                }
            }
            // Tarjan emits SCCs in reverse topological order naturally.
            // Sort within-component for determinism.
            component.sort();
            self.sccs.push(component);
        }
    }
}
