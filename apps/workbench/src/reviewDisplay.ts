import type {
  AelContractRole,
  MatchedAelContract,
  ReviewCommit,
  ReviewFileSummary,
  ReviewSession,
  ReviewStory,
  ReviewStoryDetail,
} from "./reviewTypes";

const LITERAL_NEWLINE = /\\r\\n|\\n/g;

export function unescapeLiteralNewlines(text: string): string {
  return text.replace(LITERAL_NEWLINE, "\n");
}

export function firstLine(text: string): string {
  const line = unescapeLiteralNewlines(text)
    .split("\n")
    .find((candidate) => candidate.trim().length > 0);
  return line?.trim() ?? "";
}

const SECONDARY_PATH = /(^|\/)(package(-lock)?\.json|[^/]*\.(md|lock|ya?ml|toml|json|csv|txt)|openspec|\.github|\.ael)(\/|$)/i;

type FileRank = 0 | 1 | 2;

function fileRank(file: ReviewFileSummary): FileRank {
  if (file.is_test) {
    return 1;
  }
  return SECONDARY_PATH.test(file.path) ? 2 : 0;
}

export function productionFirst(files: ReviewFileSummary[]): ReviewFileSummary[] {
  return files
    .map((file, index) => ({ file, index, rank: fileRank(file) }))
    .sort((a, b) => a.rank - b.rank || a.index - b.index)
    .map((entry) => entry.file);
}

function cleanCommit(commit: ReviewCommit): ReviewCommit {
  return { ...commit, subject: firstLine(commit.subject), body: unescapeLiteralNewlines(commit.body) };
}

function cleanStory(story: ReviewStory): ReviewStory {
  return {
    ...story,
    title: firstLine(story.title),
    intent: unescapeLiteralNewlines(story.intent),
    commits: story.commits.map(cleanCommit),
    files: productionFirst(story.files),
  };
}

export function normalizeReviewSession(session: ReviewSession): ReviewSession {
  return { ...session, stories: session.stories.map(cleanStory), commits: session.commits.map(cleanCommit) };
}

export function aelContractKey(contract: MatchedAelContract): string {
  return `${contract.kind}:${contract.entity_id}`;
}

function stem(path: string): string {
  const base = path.split("/").pop() ?? path;
  return base.replace(/\.(test|spec)\./, ".").replace(/\.[^.]+$/, "").replace(/[^a-z0-9]/gi, "").toLowerCase();
}

const DIRECT_SCORE = 100;
const VERIFIER_MATCHES_CHANGED_FILE = 50;
const LINKED_TO_BOUND_ENTITY = 40;
const HAS_VERIFIER = 10;
const RELEVANT_SCORE = 40;
const ROLE_ORDER: Record<AelContractRole, number> = { bound: 0, linked: 1 };

const OWNERSHIP_EVIDENCE = /^Ownership glob/;

function isOwnershipOnly(contract: MatchedAelContract): boolean {
  return contract.binding_evidence.every((line) => OWNERSHIP_EVIDENCE.test(line));
}

export interface RankedAelContracts {
  relevant: MatchedAelContract[];
  other: MatchedAelContract[];
}

export function rankAelContracts(
  contracts: MatchedAelContract[],
  changedFilePaths: string[],
): RankedAelContracts {
  const changedStems = new Set(changedFilePaths.map(stem));
  const boundIds = new Set(contracts.filter((c) => c.role === "bound").map((c) => c.entity_id));

  const score = (contract: MatchedAelContract): number => {
    if (contract.role === "bound") {
      return DIRECT_SCORE + (isOwnershipOnly(contract) ? 0 : 1);
    }
    const verifierHit = contract.verified_by.some((v) => changedStems.has(stem(v.file)));
    const boundHit = contract.links.some((l) => boundIds.has(l.id));
    return (
      (verifierHit ? VERIFIER_MATCHES_CHANGED_FILE : 0) +
      (boundHit ? LINKED_TO_BOUND_ENTITY : 0) +
      (contract.verified_by.length > 0 ? HAS_VERIFIER : 0)
    );
  };

  const scored = contracts
    .map((contract, index) => ({ contract, index, value: score(contract) }))
    .sort((a, b) => b.value - a.value || ROLE_ORDER[a.contract.role] - ROLE_ORDER[b.contract.role] || a.index - b.index);
  return {
    relevant: scored.filter((s) => s.value >= RELEVANT_SCORE).map((s) => s.contract),
    other: scored.filter((s) => s.value < RELEVANT_SCORE).map((s) => s.contract),
  };
}

export function changedPaths(detail: ReviewStoryDetail): string[] {
  return [...detail.file_diffs.map((d) => d.path), ...detail.changed_symbols.map((s) => s.file)];
}
