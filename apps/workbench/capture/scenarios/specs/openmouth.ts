import { always, eventually, extract } from "@antithesishq/bombadil";
import { actions, registerCustomAction, weighted } from "@antithesishq/bombadil/browser";
import {
  back,
  clicks,
  inputs,
  scroll,
} from "@antithesishq/bombadil/browser/defaults/actions";
import {
  noUncaughtExceptions,
  noUnhandledPromiseRejections,
} from "@antithesishq/bombadil/browser/defaults/properties";

export { noUncaughtExceptions, noUnhandledPromiseRejections };

const SEEDED_PATIENT_VISITS = "/dashboard/patients/00000000-0000-4000-8003-000000000001/visits";

const CRASH_RE =
  /\b(something went wrong|unexpected application error|application error|uncaught typeerror|uncaught referenceerror|failed to fetch dynamically imported module|chunkloaderror)\b/i;
const NAN_OR_INFINITY_RE =
  /(?:\bNaN\b|(?:[$€£¥₱]|PHP|USD)\s*NaN\b|\b-?Infinity\b)/;
const PAYMENT_BAD_TEXT_RE =
  /(?:\bNaN\b|(?:[$€£¥₱]|PHP|USD)\s*NaN\b|\b-?Infinity\b|(?:[$€£¥₱]|PHP|USD)\s*undefined\b)/i;
const VISIT_PAYMENT_TEXT_RE =
  /\b(treatment plans & payments|total payments this visit|payment amount)\b/i;

function isElementVisible(el: Element | null, win: Window): el is HTMLElement {
  if (!(el instanceof HTMLElement)) return false;
  const style = win.getComputedStyle(el);
  if (style.display === "none" || style.visibility === "hidden" || style.opacity === "0") {
    return false;
  }
  const rect = el.getBoundingClientRect();
  return rect.width > 0 && rect.height > 0 && el.getClientRects().length > 0;
}

function findVisiblePaymentInput(doc: Document, win: Window): HTMLInputElement | null {
  const dialog = doc.querySelector('[role="dialog"]');
  if (!dialog || !isElementVisible(dialog, win)) return null;
  const inputsList = dialog.querySelectorAll<HTMLInputElement>('input[id^="plan-payment-amount-"]');
  for (const input of Array.from(inputsList)) {
    if (!input.disabled && isElementVisible(input, win)) {
      return input;
    }
  }
  return null;
}

function findVisibleButtonByText(root: ParentNode, win: Window, text: string): HTMLButtonElement | null {
  const buttons = root.querySelectorAll("button");
  for (const button of Array.from(buttons)) {
    if ((button.textContent ?? "").trim().includes(text) && !button.disabled && isElementVisible(button, win)) {
      return button;
    }
  }
  return null;
}

const pathname = extract((state) => state.window.location.pathname);
const bodyText = extract((state) => state.document.body?.innerText ?? "");
const isAppMounted = extract((state) => (state.document.body?.innerText ?? "").trim().length > 20);
const hasViteErrorOverlay = extract(
  (state) => state.document.querySelector("vite-error-overlay") !== null,
);
const hasDialog = extract((state) => {
  const dialog = state.document.querySelector('[role="dialog"]');
  return isElementVisible(dialog, state.window);
});
const hasNewVisitButton = extract(
  (state) => findVisibleButtonByText(state.document, state.window, "New Visit") !== null,
);
const hasPaymentInput = extract(
  (state) => findVisiblePaymentInput(state.document, state.window) !== null,
);
const paymentPanelText = extract((state) => {
  const input = findVisiblePaymentInput(state.document, state.window);
  if (!input) return "";
  const dialog = state.document.querySelector('[role="dialog"]');
  const text = (dialog instanceof HTMLElement ? dialog.innerText : dialog?.textContent) ?? "";
  return VISIT_PAYMENT_TEXT_RE.test(text) ? text : "";
});

function setNativeControlValue(control: HTMLInputElement | HTMLTextAreaElement, value: string): void {
  const proto =
    control instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, "value")?.set;
  if (setter) {
    setter.call(control, value);
  } else {
    control.value = value;
  }
  control.dispatchEvent(new Event("input", { bubbles: true }));
  control.dispatchEvent(new Event("change", { bubbles: true }));
}

function findComplaintControl(doc: Document, dialog: Element): HTMLInputElement | HTMLTextAreaElement | null {
  const direct = dialog.querySelector<HTMLInputElement | HTMLTextAreaElement>(
    'textarea[name="chief_complaint"], input[name="chief_complaint"], textarea[id*="complaint" i], input[id*="complaint" i], textarea[placeholder*="complaint" i], input[placeholder*="complaint" i]',
  );
  if (direct) return direct;
  for (const label of Array.from(dialog.querySelectorAll("label"))) {
    if (!/chief complaint/i.test(label.textContent ?? "")) continue;
    const forId = label.getAttribute("for");
    const linked = forId ? doc.getElementById(forId) : label.parentElement?.querySelector("textarea, input");
    if (linked instanceof HTMLTextAreaElement || linked instanceof HTMLInputElement) {
      return linked;
    }
  }
  return dialog.querySelector<HTMLTextAreaElement>("textarea");
}

const openVisitPaymentDialog = registerCustomAction(
  "openVisitPaymentDialog",
  async (document, window) => {
    const existingDialog = document.querySelector('[role="dialog"]');
    if (!existingDialog || !isElementVisible(existingDialog, window)) {
      const newVisitBtn = findVisibleButtonByText(document, window, "New Visit");
      if (newVisitBtn) newVisitBtn.click();
      return;
    }

    if (findVisiblePaymentInput(document, window)) {
      return;
    }

    const createDraftBtn = findVisibleButtonByText(existingDialog, window, "Create Draft & Continue");
    if (createDraftBtn) {
      const complaintControl = findComplaintControl(document, existingDialog);
      if (complaintControl && !complaintControl.value.trim()) {
        complaintControl.focus();
        setNativeControlValue(complaintControl, "Routine checkup");
      }
      createDraftBtn.click();
      return;
    }

    const paymentTriggers = Array.from(
      existingDialog.querySelectorAll('[data-slot="card-title"], [data-slot="card-header"], h3, button, [role="button"]'),
    );
    for (const el of paymentTriggers) {
      if ((el.textContent ?? "").trim() === "Treatment Plans & Payments" && isElementVisible(el, window)) {
        el.scrollIntoView({ block: "center" });
        el.click();
        break;
      }
    }
  },
);

const enterPaymentAmount = registerCustomAction(
  "enterPaymentAmount",
  async (document, window, amountText: string) => {
    const input = findVisiblePaymentInput(document, window);
    if (!input) return;
    input.scrollIntoView({ block: "center" });
    input.focus();
    setNativeControlValue(input, amountText);
  },
);

const paymentUiActions = actions(() => {
  if (hasPaymentInput.current) {
    return [
      enterPaymentAmount("100"),
      enterPaymentAmount("250.50"),
      enterPaymentAmount("0"),
      enterPaymentAmount("-10"),
      enterPaymentAmount("999999"),
      enterPaymentAmount(""),
    ];
  }
  if (hasDialog.current) {
    return [openVisitPaymentDialog()];
  }
  if (pathname.current === SEEDED_PATIENT_VISITS && hasNewVisitButton.current) {
    return [openVisitPaymentDialog()];
  }
  return [];
});

const waitForBoot = actions(() => (isAppMounted.current ? [] : ["Wait"]));

const dialogBeforePayment = weighted([
  [10, paymentUiActions],
  [1, scroll],
]).when(() => isAppMounted.current && hasDialog.current && !hasPaymentInput.current);

const dialogWithPayment = weighted([
  [8, paymentUiActions],
  [2, inputs],
  [1, scroll],
]).when(() => isAppMounted.current && hasDialog.current && hasPaymentInput.current);

const waitForVisitsPage = actions(() => ["Wait"]).when(
  () => isAppMounted.current && !hasDialog.current && pathname.current === SEEDED_PATIENT_VISITS && !hasNewVisitButton.current,
);

const visitsReadyExploration = weighted([
  [10, paymentUiActions],
  [1, scroll],
]).when(() => isAppMounted.current && !hasDialog.current && pathname.current === SEEDED_PATIENT_VISITS && hasNewVisitButton.current);

const outsideDialogExploration = weighted([
  [3, clicks],
  [2, inputs],
  [1, scroll],
  [1, back],
]).when(() => isAppMounted.current && !hasDialog.current && pathname.current !== SEEDED_PATIENT_VISITS);

export const exploredActions = weighted([
  [1, waitForBoot],
  [1, waitForVisitsPage],
  [1, dialogBeforePayment],
  [1, dialogWithPayment],
  [1, visitsReadyExploration],
  [1, outsideDialogExploration],
]);

export const noReactCrashPage = always(
  () => !hasViteErrorOverlay.current && !CRASH_RE.test(bodyText.current),
);

export const noNanOrInfinityTotals = always(
  () => !NAN_OR_INFINITY_RE.test(bodyText.current),
);

export const paymentTotalsFinite = always(
  () => !hasPaymentInput.current || paymentPanelText.current.length === 0 || !PAYMENT_BAD_TEXT_RE.test(paymentPanelText.current),
);

export const appRendersContent = eventually(
  () => isAppMounted.current && !hasViteErrorOverlay.current,
).within(20, "seconds");
