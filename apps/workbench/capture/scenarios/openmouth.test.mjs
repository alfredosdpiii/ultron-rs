import assert from "node:assert/strict";
import { describe, it } from "node:test";

import { createOpenmouth } from "./openmouth.mjs";

const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;

function expectDataEnvelope(res, expectedStatus = 200) {
  assert.equal(res.status, expectedStatus);
  assert.equal(res.json.error, null);
  assert.ok("data" in res.json, "response must include data key");
  return res.json.data;
}

function expectListEnvelope(res, expectedStatus = 200) {
  const rows = expectDataEnvelope(res, expectedStatus);
  assert.ok(Array.isArray(rows), "list response data must be an array");
  assert.equal(res.json.count, rows.length, "list count must match data length");
  return rows;
}

describe("openmouth synthetic backend", () => {
  it("exports createOpenmouth() with valid params and isolated state per instance", () => {
    const a = createOpenmouth();
    const b = createOpenmouth();
    assert.match(a.params.id, UUID_RE);
    assert.equal(typeof a.params.token, "string");
    assert.ok(a.params.token.length > 0);

    const created = a.respond("POST", "/api/services", { name: "Fixture Whitening", default_price: 4500 });
    assert.equal(created.status, 201);
    const listA = expectListEnvelope(a.respond("GET", "/api/services"));
    const listB = expectListEnvelope(b.respond("GET", "/api/services"));
    assert.equal(listA.length, listB.length + 1, "mutations in one instance must not leak into another");
  });

  it("clones returned payloads so caller mutation cannot corrupt internal state", () => {
    const api = createOpenmouth();
    const first = expectDataEnvelope(api.respond("GET", `/api/patients/${api.params.id}`));
    const originalName = first.name;
    first.name = "Mutated Caller Copy";
    const second = expectDataEnvelope(api.respond("GET", `/api/patients/${api.params.id}`));
    assert.equal(second.name, originalName);
  });

  it("normalizes /api prefix and lowercase HTTP methods identically", () => {
    const api = createOpenmouth();
    const withPrefix = api.respond("get", "/api/health");
    const withoutPrefix = api.respond("GET", "/health");
    assert.deepEqual(withPrefix, withoutPrefix);
    assert.equal(withPrefix.status, 200);
    assert.equal(withPrefix.json.status, "ok");
  });

  it("serves auth, session, staff, and admin user profiles with synthetic emails only", () => {
    const api = createOpenmouth();
    const csrf = api.respond("GET", "/api/auth/csrf");
    assert.equal(csrf.status, 200);
    assert.ok(typeof csrf.json.csrf_token === "string" && csrf.json.csrf_token.length > 0);

    const me = expectDataEnvelope(api.respond("GET", "/api/me"));
    assert.match(me.id, UUID_RE);
    assert.ok(me.email.endsWith(".example"));
    assert.ok(Array.isArray(me.capabilities) && me.capabilities.length > 0);

    assert.equal(api.respond("POST", "/api/auth/login", { email: "x@example.com" }).status, 200);
    assert.deepEqual(api.respond("POST", "/api/auth/logout").json, { success: true, error: null });

    const staff = expectDataEnvelope(api.respond("GET", "/api/staff"));
    const users = expectDataEnvelope(api.respond("GET", "/api/admin/users"));
    assert.equal(staff.length, users.length);
    assert.ok(users.every((u) => u.email.endsWith(".example")));
    assert.ok(staff.every((s) => !("capabilities" in s)));
  });

  it("computes dashboard stats matching live patient, appointment, inventory, and finance state", () => {
    const api = createOpenmouth();
    const stats = expectDataEnvelope(api.respond("GET", "/api/dashboard/stats"));
    assert.equal(typeof stats.overview.totalPatients, "number");
    assert.ok(stats.overview.totalPatients >= 6);
    assert.equal(typeof stats.overview.lowStockItems, "number");
    assert.equal(typeof stats.appointments.pendingRequests, "number");
    assert.equal(typeof stats.appointments.todayScheduled, "number");
    assert.equal(typeof stats.appointments.todayCompleted, "number");
    assert.equal(stats.finance.netIncome, stats.finance.grossIncome - stats.finance.expenses);
    assert.ok(Array.isArray(stats.acquisitionSources) && stats.acquisitionSources.length > 0);
  });

  it("serves and updates onboarding state with recalculated step progress", () => {
    const api = createOpenmouth();
    const before = expectDataEnvelope(api.respond("GET", "/api/onboarding"));
    assert.equal(before.current_step_id, "invite_team");
    assert.equal(before.progress.total, 3);
    assert.equal(before.progress.completed, 2);

    const patched = expectDataEnvelope(api.respond("PATCH", "/api/onboarding", { current_step_id: "first_patient", visible: false }));
    assert.equal(patched.current_step_id, "first_patient");
    assert.equal(patched.visible, false);

    const after = expectDataEnvelope(api.respond("GET", "/api/onboarding"));
    assert.equal(after.steps.find((s) => s.id === "first_patient").current, true);
  });

  it("serves and patches settings, branding, public config, messaging, payment-links, and calendar color", () => {
    const api = createOpenmouth();
    const initial = expectDataEnvelope(api.respond("GET", "/api/settings"));
    assert.ok(initial.settings.preferences.public_booking);
    assert.equal(initial.branding.primary_color, "#2563eb");

    const updated = expectDataEnvelope(
      api.respond("PATCH", "/api/settings", { preferences: { intake: { enabled: false } } }),
    );
    assert.equal(updated.settings.preferences.intake.enabled, false);

    const prefs = expectDataEnvelope(api.respond("GET", "/api/settings/preferences"));
    assert.equal(prefs.intake.enabled, false);

    const branding = expectDataEnvelope(api.respond("PATCH", "/api/settings/branding", { accent_color: "#14b8a6" }));
    assert.equal(branding.accent_color, "#14b8a6");
    assert.equal(expectDataEnvelope(api.respond("GET", "/api/settings/branding")).accent_color, "#14b8a6");
    assert.equal(expectDataEnvelope(api.respond("GET", "/api/public/branding")).accent_color, "#14b8a6");
    assert.equal(expectDataEnvelope(api.respond("GET", "/api/public/config")).name, "Synthetic Dental Clinic");

    assert.equal(expectDataEnvelope(api.respond("GET", "/api/messaging/config")).integration.credentials_configured, false);
    assert.equal(expectDataEnvelope(api.respond("GET", "/api/payment-links/config")).credentials_configured, false);

    assert.equal(expectDataEnvelope(api.respond("GET", "/api/me/calendar-color")).custom, false);
    const cal = expectDataEnvelope(api.respond("PATCH", "/api/me/calendar-color", { color: "#059669" }));
    assert.equal(cal.color, "#059669");
    assert.equal(cal.custom, true);
  });

  it("supports patient search, category filters, pagination, CRUD, medical history, and documents", () => {
    const api = createOpenmouth();
    const allRes = api.respond("GET", "/api/patients");
    const all = expectListEnvelope(allRes);
    assert.equal(all.length, 6);
    assert.equal(allRes.json.category_counts.all, 6);
    assert.equal(allRes.json.category_counts.adults, 4);
    assert.equal(allRes.json.category_counts.pedia, 2);
    assert.equal(allRes.json.category_counts.balance_due, 2);

    const pedia = expectListEnvelope(api.respond("GET", "/api/patients?category=pedia"));
    assert.equal(pedia.length, 2);
    const searched = expectListEnvelope(api.respond("GET", "/api/patients?q=lindqvist"));
    assert.equal(searched.length, 1);
    const paged = api.respond("GET", "/api/patients?limit=2&page=2");
    assert.equal(paged.json.data.length, 2);
    assert.equal(paged.json.count, 6);

    const created = expectDataEnvelope(
      api.respond("POST", "/api/patients", { first_name: "Casey", last_name: "Ng" }),
      201,
    );
    assert.equal(created.name, "Casey Ng");
    assert.match(created.id, UUID_RE);

    const patched = expectDataEnvelope(
      api.respond("PATCH", `/api/patients/${created.id}`, { first_name: "Jordan" }),
    );
    assert.equal(patched.name, "Jordan Ng");

    assert.equal(api.respond("DELETE", `/api/patients/${created.id}`).json.success, true);
    assert.equal(api.respond("GET", `/api/patients/${created.id}`).status, 404);
    assert.equal(api.respond("PATCH", `/api/patients/${created.id}`, { first_name: "X" }).status, 404);
    assert.equal(api.respond("DELETE", `/api/patients/${created.id}`).status, 404);

    assert.equal(expectDataEnvelope(api.respond("GET", `/api/patients/${api.params.id}/medical-history`)).patient_id, api.params.id);
    assert.equal(expectDataEnvelope(api.respond("GET", "/api/patients/unknown/medical-history")), null);

    const docs = expectListEnvelope(api.respond("GET", `/api/patients/${api.params.id}/documents`));
    assert.ok(docs.length >= 1);
  });

  it("supports treatment plans, payments, records summary, notes, photos, and tooth conditions", () => {
    const api = createOpenmouth();
    const plans = expectListEnvelope(api.respond("GET", `/api/treatment-plans?patient_id=${api.params.id}`));
    assert.ok(plans.length >= 1);
    assert.equal(plans[0].status, "active");
    const payments = expectListEnvelope(api.respond("GET", `/api/treatment-plans/${plans[0].id}/payments`));
    assert.ok(Array.isArray(payments));
    assert.equal(api.respond("GET", "/api/treatment-plans/missing/payments").status, 404);

    const summary = expectDataEnvelope(api.respond("GET", `/api/treatment-records/summary?patient_id=${api.params.id}`));
    assert.equal(summary.totalBalance, summary.totalAmount - summary.totalPaid);

    const records = expectListEnvelope(api.respond("GET", `/api/treatment-records?patient_id=${api.params.id}`));
    assert.ok(records.length >= 1);
    const notes = expectListEnvelope(api.respond("GET", `/api/progress-notes?patient_id=${api.params.id}`));
    assert.ok(notes.length >= 1);
    const photos = expectListEnvelope(api.respond("GET", `/api/photos?patient_id=${api.params.id}`));
    assert.ok(photos.length >= 1);

    const allConds = expectListEnvelope(api.respond("GET", `/api/tooth-conditions?patient_id=${api.params.id}`));
    assert.ok(allConds.length >= 1);
    const visitConds = expectListEnvelope(
      api.respond("GET", `/api/tooth-conditions?patient_id=${api.params.id}&visit_id=${allConds[0].visit_id}`),
    );
    assert.ok(visitConds.length >= 1);
  });

  it("serves visits, queue filtered by date, and visit receipts", () => {
    const api = createOpenmouth();
    const visits = expectListEnvelope(api.respond("GET", "/api/visits"));
    assert.ok(visits.length >= 5);
    const single = expectDataEnvelope(api.respond("GET", `/api/visits/${visits[0].id}`));
    assert.equal(single.id, visits[0].id);
    assert.equal(api.respond("GET", "/api/visits/missing").status, 404);
    assert.deepEqual(expectListEnvelope(api.respond("GET", `/api/visits/${visits[0].id}/receipts`)), []);

    const queue = expectListEnvelope(api.respond("GET", "/api/queue?date=2026-04-01"));
    assert.ok(queue.length >= 3);
    assert.ok(queue.every((v) => v.visit_date === "2026-04-01" && v.queue_number !== null));

    const draft = expectDataEnvelope(
      api.respond("POST", "/api/visits", {
        patient_id: api.params.id,
        visit_date: "2026-04-01",
        chief_complaint: "Routine checkup",
        status: "draft",
      }),
      201,
    );
    assert.equal(draft.status, "draft");
    assert.equal(draft.patient_id, api.params.id);
    assert.equal(expectDataEnvelope(api.respond("GET", `/api/visits/${draft.id}`)).id, draft.id);
  });

  it("exposes a read-only visit payment scenario matching only patient visits routes", () => {
    const api = createOpenmouth();
    assert.ok(Array.isArray(api.scenarios) && api.scenarios.length === 1);
    const [scenario] = api.scenarios;
    assert.equal(scenario.name, "visit-treatment-plan-payments");
    assert.equal(scenario.once, true);
    assert.equal(scenario.match(`/dashboard/patients/${api.params.id}/visits`), true);
    assert.equal(scenario.match(`/dashboard/patients/${api.params.id}/documents`), false);
    assert.equal(scenario.match("/dashboard/finance"), false);
  });

  it("supports appointments date filtering, slot availability, dentists-on-duty, and CRUD", () => {
    const api = createOpenmouth();
    const day = expectListEnvelope(api.respond("GET", "/api/appointments?date=2026-03-10"));
    assert.equal(day.length, 3);
    const windowRows = expectListEnvelope(api.respond("GET", "/api/appointments?start_date=2026-03-10&end_date=2026-03-12"));
    assert.equal(windowRows.length, 5);

    const avail = expectDataEnvelope(api.respond("GET", "/api/appointments/availability?date=2026-03-10"));
    assert.equal(avail.date, "2026-03-10");
    assert.equal(avail.slots.length, 16);
    assert.equal(avail.slots[0].booked_count, 1);

    const duty = expectDataEnvelope(
      api.respond("PATCH", "/api/appointments/dentists-on-duty/2026-03-10", { dentist_on_duty_ids: ["d-1"] }),
    );
    assert.deepEqual(duty.dentist_on_duty_ids, ["d-1"]);

    const created = expectDataEnvelope(
      api.respond("POST", "/api/appointments", { patient_id: api.params.id, start_time: "15:00:00", end_time: "15:30:00", reason: "Check" }),
      201,
    );
    assert.equal(created.status, "pending");
    assert.equal(created.patient.id, api.params.id);

    const updated = expectDataEnvelope(api.respond("PATCH", `/api/appointments/${created.id}`, { status: "confirmed" }));
    assert.equal(updated.status, "confirmed");
    assert.equal(expectDataEnvelope(api.respond("GET", `/api/appointments/${created.id}`)).status, "confirmed");

    assert.equal(api.respond("DELETE", `/api/appointments/${created.id}`).json.success, true);
    assert.equal(api.respond("GET", `/api/appointments/${created.id}`).status, 404);
  });

  it("supports collection CRUD and query filters for tasks, services, inventory, contacts, and tags", () => {
    const api = createOpenmouth();
    const openTasks = expectListEnvelope(api.respond("GET", "/api/tasks?status=pending_open"));
    assert.ok(openTasks.every((t) => t.status !== "completed"));
    const limitedTasks = expectListEnvelope(api.respond("GET", "/api/tasks?limit=1"));
    assert.equal(limitedTasks.length, 1);

    const activeServices = expectListEnvelope(api.respond("GET", "/api/services?active_only=true"));
    assert.ok(activeServices.every((s) => s.is_active));

    const lowStock = expectListEnvelope(api.respond("GET", "/api/inventory/items?low_stock=true"));
    assert.ok(lowStock.length >= 1 && lowStock.every((i) => i.current_stock <= i.minimum_stock));

    for (const [base, payload] of [
      ["/api/patient-tags", { name: "VIP" }],
      ["/api/tasks", { title: "Call lab" }],
      ["/api/services", { name: "Sealant", default_price: 900 }],
      ["/api/inventory/items", { name: "Masks", current_stock: 50, minimum_stock: 10 }],
      ["/api/directory/contacts", { name: "Lab Beta" }],
    ]) {
      const created = expectDataEnvelope(api.respond("POST", base, payload), 201);
      assert.equal(expectDataEnvelope(api.respond("GET", `${base}/${created.id}`)).id, created.id);
      const patched = expectDataEnvelope(api.respond("PATCH", `${base}/${created.id}`, { notes: "updated" }));
      assert.equal(patched.notes, "updated");
      assert.equal(api.respond("DELETE", `${base}/${created.id}`).json.success, true);
      assert.equal(api.respond("GET", `${base}/${created.id}`).status, 404);
    }
  });

  it("serves finance accounts, transactions, completed visits, analytics, and daily/monthly reports", () => {
    const api = createOpenmouth();
    const activeAccounts = expectListEnvelope(api.respond("GET", "/api/finance/accounts"));
    const allAccounts = expectListEnvelope(api.respond("GET", "/api/finance/accounts?include_archived=true"));
    assert.ok(allAccounts.length > activeAccounts.length);

    assert.ok(expectListEnvelope(api.respond("GET", "/api/finance/transactions/income")).length >= 2);
    assert.ok(expectListEnvelope(api.respond("GET", "/api/finance/transactions/expenses")).length >= 1);
    assert.ok(expectListEnvelope(api.respond("GET", "/api/finance/transactions/transfers")).length >= 1);
    assert.equal(api.respond("GET", "/api/finance/transactions/accounts").status, 404);
    assert.equal(api.respond("GET", "/api/finance/transactions/unknown").status, 404);

    const completedVisits = expectListEnvelope(api.respond("GET", "/api/finance/completed-visits"));
    assert.ok(completedVisits.length >= 2 && completedVisits.every((v) => v.status === "completed"));

    assert.equal(expectDataEnvelope(api.respond("GET", "/api/finance/analytics/trend?months=4")).length, 4);
    assert.equal(expectDataEnvelope(api.respond("GET", "/api/finance/analytics/treatment-revenue?months=3")).length, 3);
    assert.equal(expectDataEnvelope(api.respond("GET", "/api/finance/analytics/top-services?limit=2")).length, 2);
    assert.equal(expectDataEnvelope(api.respond("GET", "/api/finance/analytics/daily-transactions?year=2026&month=3")).length, 5);
    assert.ok(expectDataEnvelope(api.respond("GET", "/api/finance/analytics/outstanding-balances")).total > 0);
    assert.ok(expectDataEnvelope(api.respond("GET", "/api/finance/analytics/payment-methods")).length >= 2);
    assert.ok(expectDataEnvelope(api.respond("GET", "/api/finance/analytics/revenue-by-dentist")).length >= 1);

    const monthly = expectDataEnvelope(api.respond("GET", "/api/finance/reports/monthly?year=2026&month=3"));
    assert.equal(monthly.year, 2026);
    assert.equal(monthly.netIncome, monthly.totalIncome - monthly.totalExpenses);

    const daily = expectDataEnvelope(api.respond("GET", "/api/finance/reports/daily?date=2026-03-10"));
    assert.equal(daily.date, "2026-03-10");
    assert.ok(Array.isArray(daily.accounts) && daily.accounts.length > 0);
  });

  it("returns 501 by design for unsupported routes and unmodeled mutations", () => {
    const api = createOpenmouth();
    const unsupportedCases = [
      ["GET", "/api/consent-signing/synthetic-token"],
      ["GET", "/api/finance/audit/logs"],
      ["GET", "/api/public/booking/availability"],
      ["GET", `/api/visits/${api.params.id}/receipt-preview`],
      ["GET", "/api/exports/patients"],
      ["POST", "/api/files/upload"],
      ["POST", "/api/payments"],
      ["POST", "/api/payments/charge"],
      ["POST", "/api/auth/password"],
      ["POST", `/api/visits/${api.params.id}/complete`],
    ];
    for (const [method, pathname] of unsupportedCases) {
      const res = api.respond(method, pathname, {});
      assert.equal(res.status, 501, `${method} ${pathname} must return 501`);
      assert.match(res.json.error, /not_implemented/);
    }
  });

  it("keeps core entity shapes complete across required frontend fields", () => {
    const api = createOpenmouth();
    const patient = expectDataEnvelope(api.respond("GET", `/api/patients/${api.params.id}`));
    for (const key of ["id", "organization_id", "first_name", "last_name", "name", "email", "phone", "date_of_birth", "age", "age_group", "outstanding_balance"]) {
      assert.ok(key in patient, `patient missing ${key}`);
    }
    const [appointment] = expectListEnvelope(api.respond("GET", "/api/appointments"));
    for (const key of ["id", "organization_id", "patient_id", "patient", "provider_id", "dentist_ids", "dentists", "appointment_date", "start_time", "end_time", "status"]) {
      assert.ok(key in appointment, `appointment missing ${key}`);
    }
    const [service] = expectListEnvelope(api.respond("GET", "/api/services"));
    for (const key of ["id", "name", "category", "default_price", "is_active"]) {
      assert.ok(key in service, `service missing ${key}`);
    }
    const [visit] = expectListEnvelope(api.respond("GET", "/api/queue"));
    for (const key of ["id", "organization_id", "patient_id", "patient", "status", "visit_date", "queue_number"]) {
      assert.ok(key in visit, `visit missing ${key}`);
    }
  });

  it("initializes empty payments on created treatment plans across list, create, read, and instance reset", () => {
    const api = createOpenmouth();
    const before = expectListEnvelope(api.respond("GET", `/api/treatment-plans?patient_id=${api.params.id}`));
    const created = expectDataEnvelope(
      api.respond("POST", "/api/treatment-plans", {
        patient_id: api.params.id,
        name: "Night guard",
        total_cost: 4000,
      }),
      201,
    );
    assert.deepEqual(created.payments, []);

    const readBack = expectDataEnvelope(api.respond("GET", `/api/treatment-plans/${created.id}`));
    assert.deepEqual(readBack.payments, []);
    assert.deepEqual(expectListEnvelope(api.respond("GET", `/api/treatment-plans/${created.id}/payments`)), []);

    const after = expectListEnvelope(api.respond("GET", `/api/treatment-plans?patient_id=${api.params.id}`));
    assert.equal(after.length, before.length + 1);

    const fresh = createOpenmouth();
    assert.equal(fresh.respond("GET", `/api/treatment-plans/${created.id}`).status, 404);
    assert.equal(fresh.respond("GET", `/api/treatment-plans/${created.id}/payments`).status, 404);
    assert.equal(expectListEnvelope(fresh.respond("GET", `/api/treatment-plans?patient_id=${fresh.params.id}`)).length, before.length);
  });

  it("returns defined 400 responses for empty or invalid date parameters on appointments and queue", () => {
    const api = createOpenmouth();
    const invalidDateTargets = [
      "/api/appointments?start_date=",
      "/api/appointments?end_date=",
      "/api/appointments?date=",
      "/api/appointments?start_date=not-a-date",
      "/api/appointments?end_date=not-a-date",
      "/api/appointments?start_date=2026-02-30",
      "/api/appointments?end_date=2026-02-30",
      "/api/appointments/availability?date=",
      "/api/appointments/availability?date=not-a-date",
      "/api/queue?date=",
      "/api/queue?date=not-a-date",
      "/api/queue?date=2026-02-30",
    ];
    for (const target of invalidDateTargets) {
      const res = api.respond("GET", target);
      assert.equal(res.status, 400, `${target} must return 400`);
      assert.equal(typeof res.json.error, "string", `${target} must return an error message`);
      assert.ok(res.json.error.length > 0, `${target} error message must be non-empty`);
    }
  });

  it("restricts finance transaction kind lookups to declared data entries", () => {
    const api = createOpenmouth();
    for (const kind of ["__proto__", "constructor", "toString", "valueOf", "hasOwnProperty", "accounts", "unknown"]) {
      const res = api.respond("GET", `/api/finance/transactions/${kind}`);
      assert.equal(res.status, 404, `finance kind ${kind} must return 404`);
      assert.equal(typeof res.json.error, "string");
    }
  });

  it("restricts patient category lookups to declared data entries", () => {
    const api = createOpenmouth();
    const allCount = expectListEnvelope(api.respond("GET", "/api/patients")).length;
    for (const category of ["__proto__", "constructor", "toString", "valueOf", "hasOwnProperty", "unknown"]) {
      const rows = expectListEnvelope(api.respond("GET", `/api/patients?category=${category}`));
      assert.equal(rows.length, allCount, `undeclared category ${category} must not invoke prototype properties or throw`);
    }
  });

  it("returns defined 400 responses for invalid percent-encoding in URLs", () => {
    const api = createOpenmouth();
    const badPercentTargets = [
      "/api/patients/%ZZ",
      "/api/patients/%E0%A4%A",
      "/api/finance/transactions/%",
      "/api/%ZZ",
    ];
    for (const target of badPercentTargets) {
      const res = api.respond("GET", target);
      assert.equal(res.status, 400, `${target} must return 400`);
      assert.equal(typeof res.json.error, "string");
      assert.ok(res.json.error.length > 0);
    }
  });

  it("returns defined 400 responses for malformed request URLs", () => {
    const api = createOpenmouth();
    const malformedTargets = [
      "http://[invalid",
      "//[::1",
      "http://example.com:99999/api/health",
      "",
      "   ",
    ];
    for (const target of malformedTargets) {
      const res = api.respond("GET", target);
      assert.equal(res.status, 400, `malformed URL ${JSON.stringify(target)} must return 400`);
      assert.equal(typeof res.json.error, "string");
      assert.ok(res.json.error.length > 0);
    }
  });
});
