import dagre from '@dagrejs/dagre';

const { graphlib, layout } = dagre;

type Topology = { id: string; dependencies: string[]; parent: string };
export const GRAPH_NODE = { width: 216, height: 78 };

export function layoutMissionGraph(topology: Topology[], expanded: boolean, focusId: string) {
  const graph = new graphlib.Graph().setGraph({ rankdir: 'LR', ranksep: 48, nodesep: 20, marginx: 16, marginy: 16 });
  graph.setDefaultEdgeLabel(() => ({}));
  const tasks = new Map(topology.map(spec => [spec.id, spec]));
  const roots = new Map<string, string>();
  const unresolved: string[] = [];
  const missing: { task: string; dependency: string }[] = [];
  const declared = new graphlib.Graph();

  for (const task of topology) {
    declared.setNode(task.id);
    let root = task;
    const seen = new Set([task.id]);
    while (root.parent) {
      const parent = tasks.get(root.parent);
      if (!parent || seen.has(parent.id)) {
        unresolved.push(task.id);
        root = task;
        break;
      }
      seen.add(parent.id);
      root = parent;
    }
    roots.set(task.id, expanded ? task.id : root.id);
  }

  for (const { id, dependencies } of topology) {
    for (const dependency of dependencies) {
      if (tasks.has(dependency)) declared.setEdge(dependency, id);
      else missing.push({ task: id, dependency });
    }
  }

  const included = new Set<string>();
  if (focusId && declared.hasNode(focusId)) {
    // Show the focused task and its dependency branch in either direction.
    for (const direction of ['predecessors', 'successors'] as const) {
      const visited = new Set<string>();
      const queue = [focusId];
      for (let index = 0; index < queue.length; index++) {
        const id = queue[index];
        if (visited.has(id)) continue;
        visited.add(id);
        included.add(roots.get(id)!);
        queue.push(...(declared[direction](id) || []));
      }
    }
  } else {
    for (const id of roots.values()) included.add(id);
  }
  for (const id of included) graph.setNode(id, { ...GRAPH_NODE });

  const sources = new Map<string, Array<{ from: string; to: string }>>();
  for (const { v, w } of declared.edges()) {
    const from = roots.get(v)!;
    const to = roots.get(w)!;
    if (!included.has(from) || !included.has(to) || (from === to && v !== w)) continue;
    graph.setEdge(from, to);
    const key = JSON.stringify([from, to]);
    sources.set(key, [...sources.get(key) || [], { from: v, to: w }]);
  }
  const cycles = graphlib.alg.findCycles(declared);
  const aggregationCycle = !expanded && !cycles.length && !graphlib.alg.isAcyclic(graph);
  if (graph.nodeCount()) layout(graph);
  return {
    nodes: graph.nodes().map(id => ({ id, x: graph.node(id).x, y: graph.node(id).y })),
    edges: graph.edges().map(({ v, w }) => ({
      from: v, to: w, dependencies: sources.get(JSON.stringify([v, w])) || [],
      points: graph.edge(v, w).points as Array<{ x: number; y: number }>,
    })),
    width: graph.graph().width || 0,
    height: graph.graph().height || 0,
    missing, cycles, unresolved, aggregationCycle,
  };
}
