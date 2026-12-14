import ELK from "elkjs/lib/elk.bundled.js";
import type { ArchitectureEdge, ComponentNode } from "../types";

const elk = new ELK();

export interface NodePosition {
  id: string;
  x: number;
  y: number;
  width: number;
  height: number;
}

const NODE_WIDTH = 210;
const NODE_HEIGHT = 68;

export async function computeElkLayout(
  components: ComponentNode[],
  edges: ArchitectureEdge[],
): Promise<Map<string, NodePosition>> {
  const validIds = new Set(components.map((comp) => comp.id));
  const filteredEdges = edges.filter(
    (edge) => validIds.has(edge.source) && validIds.has(edge.target) && edge.source !== edge.target,
  );

  const graph = {
    id: "root",
    layoutOptions: {
      "elk.algorithm": "layered",
      "elk.direction": "DOWN",
      "elk.edgeRouting": "ORTHOGONAL",
      "elk.spacing.nodeNode": "42",
      "elk.layered.spacing.nodeNodeBetweenLayers": "68",
      "elk.layered.nodePlacement.strategy": "NETWORK_SIMPLEX",
    },
    children: components.map((comp) => ({
      id: comp.id,
      width: NODE_WIDTH,
      height: NODE_HEIGHT,
    })),
    edges: filteredEdges.map((edge) => ({
      id: edge.id,
      sources: [edge.source],
      targets: [edge.target],
    })),
  };

  const laidOut = await elk.layout(graph);
  const positions = new Map<string, NodePosition>();
  for (const child of laidOut.children ?? []) {
    positions.set(child.id, {
      id: child.id,
      x: child.x ?? 0,
      y: child.y ?? 0,
      width: child.width ?? NODE_WIDTH,
      height: child.height ?? NODE_HEIGHT,
    });
  }
  return positions;
}
