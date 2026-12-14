import { always, eventually, extract } from "@antithesishq/bombadil";
import { actions, weighted } from "@antithesishq/bombadil/browser";
import {
  defaultActions,
  noUncaughtExceptions,
  noUnhandledPromiseRejections,
} from "@antithesishq/bombadil/browser/defaults";

export { noUncaughtExceptions, noUnhandledPromiseRejections };

const CRASH_RE =
  /\b(something went wrong|unexpected application error|application error|uncaught typeerror|uncaught referenceerror|failed to fetch dynamically imported module|chunkloaderror)\b/i;
const NAN_OR_INFINITY_RE =
  /(?:\bNaN\b|(?:[$€£¥₱]|PHP|USD)\s*NaN\b|\b-?Infinity\b)/;

const bodyText = extract((state) => state.document.body?.innerText ?? "");
const hasRendered = extract((state) => (state.document.body?.innerText ?? "").trim().length > 0);
const hasViteErrorOverlay = extract(
  (state) => state.document.querySelector("vite-error-overlay") !== null,
);

const waitForBoot = actions(() => (hasRendered.current ? [] : ["Wait"]));

export const exploredActions = weighted([
  [1, waitForBoot],
  [1, defaultActions.when(() => hasRendered.current)],
]);

export const noReactCrashPage = always(
  () => !hasViteErrorOverlay.current && !CRASH_RE.test(bodyText.current),
);

export const noNanOrInfinityTotals = always(
  () => !NAN_OR_INFINITY_RE.test(bodyText.current),
);

export const appRendersContent = eventually(
  () => hasRendered.current && !hasViteErrorOverlay.current,
).within(20, "seconds");
