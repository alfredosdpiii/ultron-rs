// Disposable in-memory stand-in for the dental backend, shaped after the frontend's
// generated API types (src/types/api.d.ts) and lib/actions/*. Every instance owns its
// own state, nothing here touches the network, real credentials or real patient data.

const ANCHOR_DATE = '2026-03-10'
const ANCHOR_TIME = '2026-03-10T09:00:00.000Z'
const KIND_CODES = {
  org: 1, user: 2, patient: 3, plan: 4, payment: 5, appt: 6, visit: 7, service: 8, account: 9, item: 10,
  contact: 11, tag: 12, task: 13, record: 14, note: 15, condition: 16, photo: 17, doc: 18, tx: 19, template: 20,
}
const CAPABILITIES = [
  'appointments.manage', 'clinical.manage', 'documents.manage', 'exports.finance', 'exports.patients',
  'finance.manage', 'messaging.manage', 'queue.manage', 'roles.manage', 'services.manage', 'settings.manage', 'users.manage',
]
const SLOT_MINUTES = 30
const STATUS_COMPLETED = 'completed'
const STATUS_PENDING = 'pending'
const STATUS_PENDING_OPEN = 'pending_open'
const MATCHES_CATEGORY = new Map([
  ['adults', (p) => p.age_group === 'adult'],
  ['pedia', (p) => p.age_group === 'pedia'],
  ['for_recall', (p) => p.for_recall],
  ['balance_due', (p) => (p.outstanding_balance ?? 0) > 0],
])
const FINANCE_TRANSACTION_KINDS = new Set(['income', 'expenses', 'transfers'])
const ISO_DATE_RE = /^\d{4}-\d{2}-\d{2}$/

const pad = (n, width) => String(n).padStart(width, '0')
const makeId = (kind, n) => `00000000-0000-4000-8${pad(KIND_CODES[kind].toString(16), 3)}-${pad(n, 12)}`
const clone = (value) => structuredClone(value)
const isRecord = (value) => typeof value === 'object' && value !== null && !Array.isArray(value)

function addDays(date, days) {
  const next = new Date(`${date}T00:00:00.000Z`)
  next.setUTCDate(next.getUTCDate() + days)
  return next.toISOString().slice(0, 10)
}

function deepMerge(base, patch) {
  if (!isRecord(base) || !isRecord(patch)) return patch
  const merged = { ...base }
  for (const [key, value] of Object.entries(patch)) merged[key] = key in base ? deepMerge(base[key], value) : value
  return merged
}

const ORG_ID = makeId('org', 1)

function seedProfiles() {
  const base = { organization_id: ORG_ID, avatar_url: null, birthday: null, created_at: ANCHOR_TIME, updated_at: ANCHOR_TIME, dentist_capable: false }
  return [
    { ...base, id: makeId('user', 1), email: 'owner@clinic.example', full_name: 'Morgan Fielding', role: 'owner', phone: '+1 555 0100', color: '#2563eb', can_manage_finance: true, capabilities: [...CAPABILITIES] },
    { ...base, id: makeId('user', 2), email: 'dentist@clinic.example', full_name: 'Dr. Sana Okafor', role: 'dentist', phone: '+1 555 0101', color: '#16a34a', can_manage_finance: false, capabilities: ['appointments.manage', 'clinical.manage', 'queue.manage'], dentist_capable: true },
    { ...base, id: makeId('user', 3), email: 'frontdesk@clinic.example', full_name: 'Rene Baptiste', role: 'staff', phone: '+1 555 0102', color: '#d97706', can_manage_finance: false, capabilities: ['appointments.manage', 'queue.manage'] },
  ]
}

function seedPatients() {
  const rows = [
    ['Avery', 'Lindqvist', '1988-04-12', 'female', 3500, ['balance_due']],
    ['Noor', 'Castellanos', '1975-11-02', 'female', 0, ['recall_due']],
    ['Jonah', 'Whitfield', '1962-07-23', 'male', 0, ['recall_overdue']],
    ['Priya', 'Raman', '1994-01-30', 'female', 1200, ['balance_due']],
    ['Theo', 'Marchetti', '2018-09-05', 'male', 0, []],
    ['Lucia', 'Ferreira', '2020-02-14', 'female', 0, []],
  ]
  return rows.map(([first, last, dob, gender, balance, reasons], index) => {
    const age = Number(ANCHOR_DATE.slice(0, 4)) - Number(dob.slice(0, 4)) - (ANCHOR_DATE.slice(5) < dob.slice(5) ? 1 : 0)
    return {
      id: makeId('patient', index + 1),
      organization_id: ORG_ID,
      first_name: first,
      last_name: last,
      name: `${first} ${last}`,
      email: `${first}.${last}@patients.example`.toLowerCase(),
      phone: `+1 555 01${pad(10 + index, 2)}`,
      date_of_birth: dob,
      gender,
      address: `${100 + index} Sample Street`,
      city: 'Exampleton',
      state: 'EX',
      zip_code: `0000${index}`,
      notes: null,
      avatar_url: null,
      acquisition_source: index % 2 ? 'referral' : 'walk_in',
      created_by: makeId('user', 1),
      emergency_contact_name: 'Sam Placeholder',
      emergency_contact_phone: '+1 555 0199',
      emergency_contact_relationship: 'friend',
      insurance_provider: null,
      insurance_policy_number: null,
      age,
      age_group: age < 18 ? 'pedia' : 'adult',
      first_visit: '2025-01-15',
      last_visit: '2026-02-20',
      for_recall: reasons.some((reason) => reason.startsWith('recall')),
      recall_reasons: reasons,
      outstanding_balance: balance,
      created_at: ANCHOR_TIME,
      inserted_at: ANCHOR_TIME,
      updated_at: ANCHOR_TIME,
    }
  })
}

const patientSummary = (patient) => ({
  id: patient.id, first_name: patient.first_name, last_name: patient.last_name, email: patient.email, phone: patient.phone,
})
const dentistSummary = (profile) => ({
  id: profile.id, name: profile.full_name, initials: profile.full_name.replace('Dr. ', '').split(' ').map((w) => w[0]).join(''), color: profile.color,
})

function seedServices() {
  const rows = [
    ['Consultation', 'Diagnostic', 500, true], ['Cleaning (Prophylaxis)', 'Preventive', 1200, true], ['Composite Filling', 'Restorative', 2500, true],
    ['Root Canal', 'Endodontic', 9000, true], ['Porcelain Crown', 'Prosthodontic', 15000, true], ['Whitening (retired)', 'Cosmetic', 7000, false],
  ]
  return rows.map(([name, category, price, active], index) => ({
    id: makeId('service', index + 1), name, description: `${name} (synthetic service)`, category, default_price: price,
    min_price: price * 0.8, max_price: price * 1.5, is_active: active, chart_condition_code: null, catalog_code: `SYN-${index + 1}`,
    catalog_source: 'default', created_at: ANCHOR_TIME, updated_at: ANCHOR_TIME,
  }))
}

function seedPlans(patients) {
  const payment = (planId, patientId, n, amount, method, plan) => ({
    id: makeId('payment', n), organization_id: ORG_ID, treatment_plan_id: planId, patient_id: patientId, amount, payment_method: method,
    payment_type: 'partial', payment_date: '2026-02-20', name: plan, procedure_name: plan, service_id: makeId('service', 3), account_id: makeId('account', 1),
    payment_group_id: null, income_transaction_id: null, notes: null, visit_id: makeId('visit', 10), payment_splits: [{ payment_method: method, amount, account_id: makeId('account', 1), income_transaction_id: null }],
    created_by: makeId('user', 1), created_at: ANCHOR_TIME, inserted_at: ANCHOR_TIME, updated_at: ANCHOR_TIME,
  })
  const plan = (n, patient, name, status, cost, payments) => ({
    id: makeId('plan', n), organization_id: ORG_ID, patient_id: patient.id, name, description: `${name} (synthetic plan)`, status, total_cost: cost,
    total_paid: payments.reduce((sum, p) => sum + p.amount, 0), service_id: makeId('service', 3), visit_id: makeId('visit', 10), payments,
    created_by: makeId('user', 1), created_at: ANCHOR_TIME, inserted_at: ANCHOR_TIME, updated_at: ANCHOR_TIME,
  })
  const [first, second] = patients
  return [
    plan(1, first, 'Full-mouth restoration', 'active', 12000, [payment(makeId('plan', 1), first.id, 1, 5000, 'cash', 'Full-mouth restoration'), payment(makeId('plan', 1), first.id, 2, 3500, 'card', 'Full-mouth restoration')]),
    plan(2, first, 'Crown on tooth 14', 'planned', 15000, []),
    plan(3, second, 'Whitening course', 'completed', 7000, [payment(makeId('plan', 3), second.id, 3, 7000, 'cash', 'Whitening course')]),
  ].map((entry) => (entry.payments.forEach((p) => { p.treatment_plan_id = entry.id }), entry))
}

function seedVisits(patients, profiles) {
  const [, dentist] = profiles
  const [first, second, third, fourth] = patients
  const visit = (n, patient, extra) => ({
    id: makeId('visit', n), organization_id: ORG_ID, patient_id: patient.id, patient: patientSummary(patient), provider_id: dentist.id,
    provider: { id: dentist.id, full_name: dentist.full_name, role: dentist.role }, dentists: [dentistSummary(dentist)], dentist_ids: [dentist.id],
    appointment_id: null, appointment: null, chief_complaint: 'Routine check', notes: null, queue_notes: null, queue_number: null, time_in_at: null,
    time_out_at: null, discount: 0, total_cost: 0, payment_method: null, treatments: [], treatment_plans: [], progress_notes: [], tooth_treatments: [],
    photos: [], conditions: [], visit_reference: `V-${1000 + n}`, created_by: makeId('user', 3), created_by_name: 'Rene Baptiste', updated_by: null,
    updated_by_name: null, created_at: ANCHOR_TIME, inserted_at: ANCHOR_TIME, updated_at: ANCHOR_TIME, ...extra,
  })
  return [
    visit(1, second, { _offset: 0, status: 'waiting', visit_date: ANCHOR_DATE, queue_number: 1, time_in_at: `${ANCHOR_DATE}T08:50:00.000Z`, chief_complaint: 'Sensitivity on the left side' }),
    visit(2, third, { _offset: 0, status: 'in_progress', visit_date: ANCHOR_DATE, queue_number: 2, time_in_at: `${ANCHOR_DATE}T08:30:00.000Z`, queue_notes: 'Wants an early slot' }),
    visit(3, fourth, { _offset: 0, status: 'waiting', visit_date: ANCHOR_DATE, queue_number: 3, time_in_at: `${ANCHOR_DATE}T09:05:00.000Z`, chief_complaint: 'Follow-up on filling' }),
    visit(10, first, { status: STATUS_COMPLETED, visit_date: '2026-02-20', time_in_at: '2026-02-20T09:00:00.000Z', time_out_at: '2026-02-20T10:15:00.000Z', total_cost: 8500, payment_method: 'cash', chief_complaint: 'Cleaning and filling' }),
    visit(11, first, { status: STATUS_COMPLETED, visit_date: '2026-01-14', time_in_at: '2026-01-14T09:00:00.000Z', time_out_at: '2026-01-14T09:45:00.000Z', total_cost: 1200, payment_method: 'card' }),
  ]
}

function seedAppointments(patients, profiles) {
  const [, dentist] = profiles
  const rows = [
    [0, '09:00:00', '09:30:00', 0, 'confirmed', 'Cleaning'], [0, '10:00:00', '11:00:00', 1, 'pending', 'Consultation'],
    [0, '13:30:00', '14:30:00', 2, 'checked_in', 'Filling'], [1, '09:30:00', '10:30:00', 3, 'confirmed', 'Crown fitting'],
    [2, '11:00:00', '11:30:00', 4, 'completed', 'Pediatric check-up'],
  ]
  return rows.map(([offset, start, end, patientIndex, status, reason], index) => ({
    id: makeId('appt', index + 1), _offset: offset, organization_id: ORG_ID, patient_id: patients[patientIndex].id, patient: patientSummary(patients[patientIndex]),
    provider_id: dentist.id, dentist_ids: [dentist.id], dentists: [dentistSummary(dentist)], start_time: start, end_time: end, status, reason,
    chief_complaint: reason, notes: null, acquisition_source: null, created_by: makeId('user', 3), created_at: ANCHOR_TIME, updated_at: ANCHOR_TIME,
  }))
}

function seedFinance() {
  const account = (n, name, type, balance) => ({
    id: makeId('account', n), organization_id: ORG_ID, name, account_type: type, color: '#2563eb', current_balance: balance, initial_balance: 0,
    is_active: true, is_archived: false, notes: null, created_at: ANCHOR_TIME, inserted_at: ANCHOR_TIME, updated_at: ANCHOR_TIME,
  })
  const tx = (n, kind, amount, extra) => ({
    id: makeId('tx', n), organization_id: ORG_ID, amount, total_amount: amount, transaction_date: '2026-02-20', description: `Synthetic ${kind} ${n}`,
    notes: null, account_id: makeId('account', 1), payment_splits: [], created_at: ANCHOR_TIME, inserted_at: ANCHOR_TIME, updated_at: ANCHOR_TIME, ...extra,
  })
  return {
    accounts: [account(1, 'Cash drawer', 'cash', 18500), account(2, 'Card terminal', 'bank', 42000), account(3, 'Petty cash (archived)', 'cash', 0)].map((a, i) => (i === 2 ? { ...a, is_archived: true, is_active: false } : a)),
    income: [tx(1, 'income', 5000, { category: 'treatment', payment_method: 'cash', patient_id: makeId('patient', 1), name: 'Treatment payment' }), tx(2, 'income', 1200, { category: 'treatment', payment_method: 'card', patient_id: makeId('patient', 4), name: 'Cleaning' })],
    expenses: [tx(3, 'expense', 800, { category: 'supplies', name: 'Dental supplies' })],
    transfers: [tx(4, 'transfer', 2000, { from_account_id: makeId('account', 1), to_account_id: makeId('account', 2), name: 'Bank deposit' })],
  }
}

function seedDatabase() {
  const profiles = seedProfiles()
  const patients = seedPatients()
  const patientId = (n) => makeId('patient', n)
  const stamps = { created_at: ANCHOR_TIME, inserted_at: ANCHOR_TIME, updated_at: ANCHOR_TIME, organization_id: ORG_ID }
  return {
    profiles,
    patients,
    plans: seedPlans(patients),
    visits: seedVisits(patients, profiles),
    appointments: seedAppointments(patients, profiles),
    services: seedServices(),
    finance: seedFinance(),
    tasks: [
      { id: makeId('task', 1), title: 'Confirm tomorrow\'s appointments', status: 'pending', priority: 'high', due_date: ANCHOR_DATE, assigned_to: makeId('user', 3), patient_id: null, ...stamps },
      { id: makeId('task', 2), title: 'Reorder gloves', status: 'pending', priority: 'normal', due_date: addDays(ANCHOR_DATE, 2), assigned_to: makeId('user', 1), patient_id: null, ...stamps },
      { id: makeId('task', 3), title: 'Send treatment estimate', status: 'completed', priority: 'low', due_date: addDays(ANCHOR_DATE, -1), assigned_to: makeId('user', 3), patient_id: patientId(1), ...stamps },
    ],
    inventory: [
      ['Nitrile gloves (M)', 'Consumables', 40, 20, null], ['Local anesthetic', 'Medication', 6, 10, '2026-06-30'],
      ['Composite resin A2', 'Restorative', 12, 5, '2027-01-31'], ['Face masks', 'Consumables', 4, 15, null],
    ].map(([name, category, stock, minimum, expires], index) => ({ id: makeId('item', index + 1), name, category, current_stock: stock, minimum_stock: minimum, expiration_date: expires, ...stamps })),
    contacts: [
      { id: makeId('contact', 1), name: 'Brightline Dental Lab', contact_type: 'laboratory', company: 'Brightline Labs', phone: '+1 555 0150', email: 'orders@lab.example', address: null, website: null, notes: null, ...stamps },
      { id: makeId('contact', 2), name: 'Dr. Imani Brooks', contact_type: 'referral', company: null, phone: '+1 555 0151', email: 'imani@referrals.example', address: null, website: null, notes: null, ...stamps },
    ],
    tags: [
      { id: makeId('tag', 1), name: 'VIP', color: '#7c3aed', ...stamps },
      { id: makeId('tag', 2), name: 'Anxious', color: '#ea580c', ...stamps },
    ],
    records: [
      { id: makeId('record', 1), patient_id: patientId(1), visit_id: makeId('visit', 10), procedure: 'Composite filling', name: 'Composite filling', record_date: '2026-02-20', total_amount: 8500, paid_amount: 5000, balance: 3500, payment_method: 'cash', account_id: makeId('account', 1), dentist_id: makeId('user', 2), notes: null, income_transaction_id: null, created_by: makeId('user', 1), ...stamps },
      { id: makeId('record', 2), patient_id: patientId(1), visit_id: makeId('visit', 11), procedure: 'Cleaning', name: 'Cleaning', record_date: '2026-01-14', total_amount: 1200, paid_amount: 1200, balance: 0, payment_method: 'card', account_id: makeId('account', 2), dentist_id: makeId('user', 2), notes: null, income_transaction_id: null, created_by: makeId('user', 1), ...stamps },
    ],
    notes: [
      { id: makeId('note', 1), patient_id: patientId(1), visit_id: makeId('visit', 10), visit_date: '2026-02-20', name: 'Visit note', chief_complaint: 'Cleaning and filling', subjective: 'No pain reported.', objective: 'Mild plaque, cavity on 14.', assessment: 'Caries on 14.', plan: 'Composite filling, recall in 6 months.', parent_note_id: null, created_by: makeId('user', 2), created_by_name: 'Dr. Sana Okafor', updated_by: null, updated_by_name: null, ...stamps },
    ],
    conditions: [
      { id: makeId('condition', 1), patient_id: patientId(1), visit_id: makeId('visit', 10), tooth_number: '14', condition_code: 'caries', surface: 'O', name: 'Caries', progress_note_id: makeId('note', 1), created_by: makeId('user', 2), ...stamps },
      { id: makeId('condition', 2), patient_id: patientId(1), visit_id: makeId('visit', 10), tooth_number: '19', condition_code: 'filling', surface: 'MO', name: 'Filling', progress_note_id: null, created_by: makeId('user', 2), ...stamps },
      { id: makeId('condition', 3), patient_id: patientId(1), visit_id: null, tooth_number: '30', condition_code: 'crown', surface: null, name: 'Crown', progress_note_id: null, created_by: makeId('user', 2), ...stamps },
    ],
    photos: [
      { id: makeId('photo', 1), patient_id: patientId(1), visit_id: makeId('visit', 10), name: 'Pre-op bitewing', description: null, file_name: 'bitewing.png', file_size: 1024, file_url: null, signedUrl: null, urlExpiresAt: null, mime_type: 'image/png', photo_type: 'xray', photo_date: '2026-02-20', tooth_number: '14', treatment_id: null, uploaded_by: makeId('user', 2), view_angle: null, ...stamps },
      { id: makeId('photo', 2), patient_id: patientId(1), visit_id: null, name: 'Smile baseline', description: null, file_name: 'smile.png', file_size: 2048, file_url: null, signedUrl: null, urlExpiresAt: null, mime_type: 'image/png', photo_type: 'intraoral', photo_date: '2026-01-14', tooth_number: null, treatment_id: null, uploaded_by: makeId('user', 2), view_angle: 'front', ...stamps },
    ],
    documents: [
      { id: makeId('doc', 1), patient_id: patientId(1), visit_id: makeId('visit', 10), document_type: 'prescription', status: 'finalized', title: 'Amoxicillin 500mg', issue_date: '2026-02-20', procedure_name: null, template_id: null, content: { body: 'Take one capsule three times daily.' }, data: {}, snapshot: {}, provider_details: {}, provider_user_id: makeId('user', 2), signature_id: null, signature_path: null, content_hash: null, finalized_at: ANCHOR_TIME, finalized_by: makeId('user', 2), created_by: makeId('user', 2), source_content_type: null, source_file_name: null, source_file_path: null, source_file_url: null, print_url: '', ...stamps },
    ],
    medicalHistory: {
      id: makeId('note', 90), patient_id: patientId(1), allergies: 'Penicillin', current_medications: 'None', previous_surgeries: null, previous_dental_problems: null, other_conditions: null,
      has_diabetes: false, has_asthma: false, has_heart_disease: false, has_high_blood_pressure: false, has_no_medical_conditions: false, has_epilepsy: false, has_bleeding_disorder: false, has_liver_disease: false,
      has_cancer: false, has_thyroid_disorder: false, has_hepatitis: false, has_arthritis: false, has_hiv: false, has_kidney_disease: false, gum_bleeding: true, sensitive_teeth: true, fear_of_dentist: false,
      covid_vaccinated: true, covid_vaccination_date: null, recent_covid_exposure: false, recent_covid_symptoms: false, treatment_consent: true, privacy_consent: true, created_by: makeId('user', 1), ...stamps,
    },
    settings: {
      organization_id: ORG_ID, id: makeId('org', 2), plan_key: 'synthetic', support_contact: null, data: {}, feature_flags: {}, onboarding_state: {}, preferences: seedPreferences(), inserted_at: ANCHOR_TIME, updated_at: ANCHOR_TIME,
    },
    branding: { id: makeId('org', 3), organization_id: ORG_ID, primary_color: '#2563eb', accent_color: '#0ea5e9', logo_path: null, icon_path: null, document_header: 'Synthetic Dental Clinic', document_footer: null, show_powered_by: true, data: {}, inserted_at: ANCHOR_TIME, updated_at: ANCHOR_TIME },
    onboarding: { status: 'active', visible: true, replay: false, completed_at: null, skipped_at: null, current_step_id: 'invite_team' },
    calendarColor: { color: '#2563eb', custom: false, dentist_capable: true },
    dentistsOnDuty: {},
    counters: {},
  }
}

function seedPreferences() {
  return {
    pricing: { show_charting_prices: true, show_treatment_plan_prices: true },
    queue: { allow_walk_in_registration: true, auto_create_appointment_from_queue: true, show_quick_notes: true },
    service_catalog: { allow_custom_general_procedures: true, allow_restore_defaults: true, charting_requires_service: false, default_template: 'general_dentistry', seed_defaults: true },
    public_booking: { enabled: false, booked_statuses: ['pending', 'confirmed'], closes_at: '17:00', opens_at: '09:00', create_patient_on_booking: true, max_days_ahead: 60, minimum_notice_minutes: 60, scheduling_policy: 'bounded_slots', slot_minutes: 30, utc_offset_minutes: 0 },
    intake: { require_acquisition_source: false, show_acquisition_source: true, show_medical_conditions: true, show_notes: true, structured_medical_conditions: true },
    scheduling: { auto_complete_appointment_on_clinical_notes: false, default_slot_capacity: 2, enforce_slot_capacity: false, slot_capacity_from_dentists_on_duty: false, slot_interval_minutes: SLOT_MINUTES, time_format: '12h' },
    patients: { highlight_medical_alerts: true, rich_text_clinical_notes: true, show_expanded_patient_header: true, visit_based_uploads: false },
    finance: { allow_split_payments: true, audit_column_map: {}, currency: 'USD', income_categories_from_services: true, payment_account_map: {}, sync_treatment_plan_and_finance: true, track_dentists_on_duty: false },
    documents: { custom_consent_templates: false },
    receipts: { default_message_template: 'Thank you for visiting.', email_after_visit: false, preview_before_send: true },
  }
}

const ok = (json, status = 200) => ({ status, json })
const data = (value) => ok({ data: value, error: null })
const listOf = (rows) => ok({ data: rows, count: rows.length, error: null })
const badRequest = (message) => ok({ error: message }, 400)
const notFound = (what) => ok({ error: `${what} not found` }, 404)
const unsupported = (method, path) => ok({ error: `not_implemented: ${method} ${path} has no synthetic fixture` }, 501)

function isIsoDate(value) {
  if (typeof value !== 'string' || !ISO_DATE_RE.test(value)) return false
  const parsed = new Date(`${value}T00:00:00.000Z`)
  return !Number.isNaN(parsed.getTime()) && parsed.toISOString().slice(0, 10) === value
}

function readDateParam(query, name) {
  const raw = query.get(name)
  if (raw === null) return { ok: true, value: null }
  if (!isIsoDate(raw)) return { ok: false, error: badRequest(`invalid ${name}`) }
  return { ok: true, value: raw }
}

function decodeSegment(segment) {
  try {
    return decodeURIComponent(segment)
  } catch (error) {
    if (error instanceof URIError) return null
    throw error
  }
}

function parseTarget(target) {
  if (typeof target !== 'string' || !target.trim()) return { ok: false, error: badRequest('invalid request URL') }
  const url = URL.parse(target, 'http://fixture.invalid')
  if (!url) return { ok: false, error: badRequest('invalid request URL') }
  const pathname = url.pathname.replace(/^\/api(?=\/|$)/, '') || '/'
  for (const segment of pathname.split('/')) {
    if (segment.includes('%') && decodeSegment(segment) === null) {
      return { ok: false, error: badRequest('invalid percent-encoding in URL') }
    }
  }
  return { ok: true, path: pathname, query: url.searchParams }
}

function compile(pattern) {
  const keys = []
  const source = pattern.replace(/:(\w+)/g, (_, key) => (keys.push(key), '([^/]+)'))
  const regex = new RegExp(`^${source}$`)
  return (path) => {
    const match = regex.exec(path)
    return match ? Object.fromEntries(keys.map((key, index) => [key, decodeURIComponent(match[index + 1])])) : null
  }
}

function emitDated(row, base) {
  const { _offset, ...rest } = row
  if (_offset === undefined) return rest
  const dateField = rest.appointment_date === undefined && 'start_time' in rest ? 'appointment_date' : 'visit_date'
  return { ...rest, [dateField]: addDays(base, _offset) }
}

const byPatient = (all, query) => (query.get('patient_id') ? all.filter((row) => row.patient_id === query.get('patient_id')) : all)

function registerCoreRoutes(api) {
  const { db, profile, route } = api
  const preferences = () => deepMerge(seedPreferences(), db.settings.preferences)

  route('GET', '/auth/csrf', () => ok({ csrf_token: 'synthetic-csrf-token' }))
  route('GET', '/me', () => data(profile))
  route('POST', '/auth/login', () => data(profile))
  route('POST', '/auth/logout', () => ok({ success: true, error: null }))
  route('GET', '/health', () => ok({ status: 'ok' }))

  route('GET', '/dashboard/stats', () => {
    const sources = new Map()
    for (const patient of db.patients) sources.set(patient.acquisition_source, (sources.get(patient.acquisition_source) ?? 0) + 1)
    const income = db.finance.income.reduce((sum, tx) => sum + tx.amount, 0)
    const expenses = db.finance.expenses.reduce((sum, tx) => sum + tx.amount, 0)
    const today = db.appointments.filter((a) => a._offset === 0)
    return ok({
      data: {
        overview: {
          totalPatients: db.patients.length,
          newPatientsThisMonth: 2,
          birthdayCelebrants: 1,
          lowStockItems: db.inventory.filter((i) => i.current_stock <= i.minimum_stock).length,
        },
        appointments: {
          pendingRequests: db.appointments.filter((a) => a.status === STATUS_PENDING).length,
          todayScheduled: today.length,
          todayCompleted: today.filter((a) => a.status === STATUS_COMPLETED).length,
        },
        finance: { grossIncome: income, expenses, netIncome: income - expenses },
        acquisitionSources: [...sources].map(([source, count]) => ({ source, count })),
      },
      error: null,
    })
  })

  route('GET', '/onboarding', () => {
    const stepDefs = [
      ['invite_team', 'Invite your team', '/dashboard/admin/users'],
      ['add_services', 'Review your services', '/dashboard/services'],
      ['first_patient', 'Add a patient', '/dashboard/patients'],
    ]
    const steps = stepDefs.map(([id, title, href]) => ({
      id, title, href, description: `${title} (synthetic step)`,
      completed: id !== db.onboarding.current_step_id, auto_completed: false, current: id === db.onboarding.current_step_id,
    }))
    const completed = steps.filter((step) => step.completed).length
    return data({ ...db.onboarding, steps, progress: { completed, total: steps.length, percent: Math.round((completed / steps.length) * 100) } })
  })
  route('PATCH', '/onboarding', (ctx) => {
    Object.assign(db.onboarding, ctx.body)
    return data(db.onboarding)
  })

  route('GET', '/settings', () => data({ settings: { ...db.settings, preferences: preferences() }, branding: db.branding, integrations: [] }))
  route('PATCH', '/settings', (ctx) => {
    db.settings = deepMerge(db.settings, ctx.body)
    return data({ settings: { ...db.settings, preferences: preferences() }, branding: db.branding, integrations: [] })
  })
  route('GET', '/settings/preferences', () => data(preferences()))
  route('GET', '/settings/branding', () => data(db.branding))
  route('PATCH', '/settings/branding', (ctx) => {
    Object.assign(db.branding, ctx.body)
    return data(db.branding)
  })
  route('GET', '/public/branding', () => data({
    primary_color: db.branding.primary_color, accent_color: db.branding.accent_color,
    logo_path: null, icon_path: null, document_header: db.branding.document_header, show_powered_by: true,
  }))
  route('GET', '/public/config', () => data({ name: 'Synthetic Dental Clinic', public_booking: preferences().public_booking, intake: preferences().intake }))
  route('GET', '/messaging/config', () => data({
    integration: { provider: '8x8', enabled: false, status: 'disabled', credentials_configured: false, config: {}, organization_id: ORG_ID },
    preferences: { channel: 'sms', reminders_enabled: false, quiet_hours_action: 'delay', quiet_hours_start: null, quiet_hours_end: null, timezone: 'UTC', organization_id: ORG_ID },
    templates: [{ id: makeId('template', 1), name: 'Appointment reminder', channel: 'sms', trigger: 'appointment_24h', offset_minutes: 1440, enabled: true, body: 'Reminder: you have an appointment tomorrow.', organization_id: ORG_ID }],
    recent_deliveries: [],
  }))
  route('GET', '/payment-links/config', () => data({ provider: 'xendit', enabled: false, status: 'disabled', credentials_configured: false, webhook_configured: false, config: {}, organization_id: ORG_ID }))
  route('GET', '/me/calendar-color', () => data(db.calendarColor))
  route('PATCH', '/me/calendar-color', (ctx) => {
    Object.assign(db.calendarColor, ctx.body, { custom: true })
    return data(db.calendarColor)
  })
  route('GET', '/staff', () => data(db.profiles.map(({ capabilities, organization_id, created_at, updated_at, ...staff }) => staff)))
  route('GET', '/admin/users', () => data(db.profiles))
}

function registerPatientAndClinicalRoutes(api) {
  const { db, route, collection, nextId } = api
  const findPatient = (id) => db.patients.find((p) => p.id === id)

  route('GET', '/patients', (ctx) => {
    const { query } = ctx
    const term = (query.get('q') ?? '').toLowerCase()
    const category = query.get('category')
    const categoryPredicate = category ? MATCHES_CATEGORY.get(category) : undefined
    const matching = db.patients.filter((p) => (
      (!term || [p.name, p.email, p.phone].some((v) => v?.toLowerCase().includes(term)))
      && (!categoryPredicate || categoryPredicate(p))
    ))
    const limit = Number(query.get('limit')) || 20
    const page = Number(query.get('page')) || 1
    const counts = { all: db.patients.length, adults: 0, pedia: 0, for_recall: 0, balance_due: 0 }
    for (const [name, predicate] of MATCHES_CATEGORY) counts[name] = db.patients.filter(predicate).length
    return ok({ data: matching.slice((page - 1) * limit, page * limit), count: matching.length, category_counts: counts, error: null })
  })
  route('GET', '/patients/:id', (ctx) => {
    const patient = findPatient(ctx.params.id)
    return patient ? data(patient) : notFound('patient')
  })
  route('POST', '/patients', (ctx) => {
    const [template] = seedPatients()
    const patient = { id: nextId('patient'), ...template, ...ctx.body }
    patient.id = ctx.body.id ?? nextId('patient')
    patient.name = `${patient.first_name} ${patient.last_name}`
    db.patients.push(patient)
    return ok({ data: patient, error: null }, 201)
  })
  route('PATCH', '/patients/:id', (ctx) => {
    const patient = findPatient(ctx.params.id)
    if (!patient) return notFound('patient')
    Object.assign(patient, ctx.body)
    patient.name = `${patient.first_name} ${patient.last_name}`
    return data(patient)
  })
  route('DELETE', '/patients/:id', (ctx) => {
    const index = db.patients.findIndex((p) => p.id === ctx.params.id)
    if (index < 0) return notFound('patient')
    db.patients.splice(index, 1)
    return ok({ success: true, error: null })
  })
  route('GET', '/patients/:id/medical-history', (ctx) => data(ctx.params.id === db.medicalHistory.patient_id ? db.medicalHistory : null))
  route('GET', '/patients/:id/documents', (ctx) => listOf(db.documents.filter((d) => d.patient_id === ctx.params.id)))

  collection('/patient-tags', 'tag', () => db.tags)
  collection('/treatment-plans', 'plan', () => db.plans, { filter: byPatient, defaults: () => ({ payments: [] }) })
  route('GET', '/treatment-plans/:id/payments', (ctx) => {
    const plan = db.plans.find((p) => p.id === ctx.params.id)
    return plan ? listOf(plan.payments) : notFound('treatment plan')
  })
  route('GET', '/treatment-records/summary', (ctx) => {
    const records = byPatient(db.records, ctx.query)
    const sum = (key) => records.reduce((total, record) => total + record[key], 0)
    return data({ totalAmount: sum('total_amount'), totalPaid: sum('paid_amount'), totalBalance: sum('balance') })
  })
  collection('/treatment-records', 'record', () => db.records, { filter: byPatient })
  collection('/progress-notes', 'note', () => db.notes, { filter: byPatient })
  collection('/photos', 'photo', () => db.photos, { filter: byPatient })
  route('GET', '/tooth-conditions', (ctx) => {
    const visitId = ctx.query.get('visit_id')
    const rows = byPatient(db.conditions, ctx.query)
    return listOf(visitId ? rows.filter((row) => row.visit_id === visitId) : rows)
  })
}

function registerSchedulingAndOperationsRoutes(api) {
  const { db, route, collection, nextId, stampNew } = api
  const [, primaryDentist] = db.profiles

  route('GET', '/visits', (ctx) => listOf(byPatient(db.visits, ctx.query).map((visit) => emitDated(visit, ANCHOR_DATE))))
  route('GET', '/visits/:id', (ctx) => {
    const visit = db.visits.find((v) => v.id === ctx.params.id)
    return visit ? data(emitDated(visit, ANCHOR_DATE)) : notFound('visit')
  })
  route('POST', '/visits', (ctx) => {
    const body = ctx.body ?? {}
    const patient = db.patients.find((p) => p.id === body.patient_id) ?? db.patients[0]
    const dentistIds = Array.isArray(body.dentist_ids) && body.dentist_ids.length > 0 ? body.dentist_ids : [primaryDentist.id]
    const dentists = dentistIds.map((id) => db.profiles.find((p) => p.id === id) ?? primaryDentist)
    const created = {
      id: nextId('visit'), patient_id: patient.id, patient: patientSummary(patient), provider_id: dentists[0].id,
      provider: { id: dentists[0].id, full_name: dentists[0].full_name, role: dentists[0].role },
      dentists: dentists.map(dentistSummary), dentist_ids: dentists.map((d) => d.id),
      appointment_id: body.appointment_id ?? null, appointment: null, visit_date: body.visit_date ?? ANCHOR_DATE,
      chief_complaint: body.chief_complaint ?? '', notes: body.notes ?? null, queue_notes: null, queue_number: null,
      time_in_at: null, time_out_at: null, status: body.status ?? 'draft', discount: 0, total_cost: 0,
      payment_method: null, treatments: [], treatment_plans: [], progress_notes: [], tooth_treatments: [],
      photos: [], conditions: [], visit_reference: `V-${1100 + db.visits.length}`,
      created_by: api.profile.id, created_by_name: api.profile.full_name, updated_by: null, updated_by_name: null,
      ...stampNew(),
    }
    db.visits.push(created)
    return ok({ data: created, error: null }, 201)
  })
  route('GET', '/visits/:id/receipts', () => listOf([]))
  route('GET', '/queue', (ctx) => {
    const dateParam = readDateParam(ctx.query, 'date')
    if (!dateParam.ok) return dateParam.error
    const date = dateParam.value ?? ANCHOR_DATE
    const queued = db.visits.filter((visit) => visit.queue_number !== null)
    return listOf(queued.map((visit) => emitDated(visit, date)).filter((visit) => visit.visit_date === date))
  })

  route('GET', '/appointments', (ctx) => {
    const { query } = ctx
    const startParam = readDateParam(query, 'start_date')
    if (!startParam.ok) return startParam.error
    const endParam = readDateParam(query, 'end_date')
    if (!endParam.ok) return endParam.error
    const dateParam = readDateParam(query, 'date')
    if (!dateParam.ok) return dateParam.error
    const start = startParam.value ?? dateParam.value ?? ANCHOR_DATE
    const end = endParam.value ?? dateParam.value
    const hasLowerBound = Boolean(startParam.value || dateParam.value)
    const rows = byPatient(db.appointments, query).map((row) => emitDated(row, start))
    return listOf(rows.filter((row) => (!end || row.appointment_date <= end) && (!hasLowerBound || row.appointment_date >= start)))
  })
  route('GET', '/appointments/availability', (ctx) => {
    const dateParam = readDateParam(ctx.query, 'date')
    if (!dateParam.ok) return dateParam.error
    const date = dateParam.value ?? ANCHOR_DATE
    const booked = db.appointments.filter((a) => a._offset === 0).map((a) => a.start_time)
    const slots = []
    for (let minutes = 9 * 60; minutes < 17 * 60; minutes += SLOT_MINUTES) {
      const clock = (m) => `${pad(Math.floor(m / 60), 2)}:${pad(m % 60, 2)}:00`
      const bookedCount = booked.filter((time) => time === clock(minutes)).length
      slots.push({ start_time: clock(minutes), end_time: clock(minutes + SLOT_MINUTES), booked_count: bookedCount, capacity: 2, remaining: 2 - bookedCount, available: bookedCount < 2 })
    }
    return data({
      date, slot_interval_minutes: SLOT_MINUTES, opens_at: '09:00:00', closes_at: '17:00:00',
      enforce_slot_capacity: false, default_slot_capacity: 2, slot_capacity_from_dentists_on_duty: false,
      capacity: 2, capacity_source: 'default', dentist_on_duty_ids: db.dentistsOnDuty[date] ?? [primaryDentist.id], slots,
    })
  })
  route('GET', '/appointments/:id', (ctx) => {
    const row = db.appointments.find((a) => a.id === ctx.params.id)
    return row ? data(emitDated(row, ANCHOR_DATE)) : notFound('appointment')
  })
  route('POST', '/appointments', (ctx) => {
    const patient = db.patients.find((p) => p.id === ctx.body.patient_id)
    const row = { id: nextId('appt'), ...stampNew(), status: STATUS_PENDING, dentists: [], dentist_ids: [], patient: patient ? patientSummary(patient) : null, ...ctx.body }
    db.appointments.push(row)
    return ok({ data: row, error: null }, 201)
  })
  route('PATCH', '/appointments/dentists-on-duty/:date', (ctx) => {
    db.dentistsOnDuty[ctx.params.date] = ctx.body.dentist_on_duty_ids ?? []
    return data({ date: ctx.params.date, dentist_on_duty_ids: db.dentistsOnDuty[ctx.params.date] })
  })
  route('PATCH', '/appointments/:id', (ctx) => {
    const row = db.appointments.find((a) => a.id === ctx.params.id)
    if (!row) return notFound('appointment')
    Object.assign(row, ctx.body)
    return data(emitDated(row, ANCHOR_DATE))
  })
  route('DELETE', '/appointments/:id', (ctx) => {
    const index = db.appointments.findIndex((a) => a.id === ctx.params.id)
    if (index < 0) return notFound('appointment')
    db.appointments.splice(index, 1)
    return ok({ success: true, error: null })
  })

  collection('/tasks', 'task', () => db.tasks, {
    filter: (all, query) => {
      const status = query.get('status')
      const filtered = status === STATUS_PENDING_OPEN
        ? all.filter((t) => t.status !== STATUS_COMPLETED)
        : status ? all.filter((t) => t.status === status) : all
      return filtered.slice(0, Number(query.get('limit')) || filtered.length)
    },
  })
  collection('/services', 'service', () => db.services, { filter: (all, query) => (query.get('active_only') === 'true' ? all.filter((s) => s.is_active) : all) })
  collection('/inventory/items', 'item', () => db.inventory, {
    filter: (all, query) => (query.get('low_stock') === 'true' ? all.filter((i) => i.current_stock <= i.minimum_stock) : all),
  })
  collection('/directory/contacts', 'contact', () => db.contacts)
}

function registerFinanceRoutes(api) {
  const { db, route } = api
  const months = (count) => Array.from({ length: Number(count) || 6 }, (_, index) => {
    const date = new Date(Date.UTC(2026, 2 - index, 1))
    return { date, month: date.toLocaleString('en-US', { month: 'short', timeZone: 'UTC' }), year: date.getUTCFullYear(), monthNum: date.getUTCMonth() + 1 }
  }).reverse()

  route('GET', '/finance/accounts', (ctx) => listOf(db.finance.accounts.filter((a) => ctx.query.get('include_archived') === 'true' || !a.is_archived)))
  route('GET', '/finance/transactions/:kind', (ctx) => (FINANCE_TRANSACTION_KINDS.has(ctx.params.kind) ? listOf(db.finance[ctx.params.kind]) : notFound('transaction kind')))
  route('GET', '/finance/completed-visits', () => listOf(db.visits.filter((v) => v.status === STATUS_COMPLETED).map((v) => ({
    id: v.id, organization_id: ORG_ID, patient_id: v.patient_id, patient: v.patient, status: STATUS_COMPLETED, visit_date: v.visit_date, finance_date: v.visit_date, total_cost: v.total_cost, discount: 0,
    payment_method: v.payment_method, payment_splits: [], payment_account_id: makeId('account', 1), payment_account_name: 'Cash drawer', provider_id: v.provider_id, provider_name: 'Dr. Sana Okafor',
    processed_by_name: 'Morgan Fielding', visit_reference: v.visit_reference, time_out_at: v.time_out_at, completed_at: v.time_out_at, created_at: v.created_at, updated_at: v.updated_at,
  }))))
  route('GET', '/finance/analytics/trend', (ctx) => data(months(ctx.query.get('months')).map((m, i) => ({
    month: m.month, monthYear: `${m.month} ${m.year}`, monthNum: m.monthNum, year: m.year, income: 20000 + i * 1500, expenses: 8000 + i * 400, net: 12000 + i * 1100,
  }))))
  route('GET', '/finance/analytics/treatment-revenue', (ctx) => data(months(ctx.query.get('months')).map((m, i) => ({
    month: m.month, monthYear: `${m.month} ${m.year}`, revenue: 15000 + i * 900, treatmentCount: 10 + i,
  }))))
  route('GET', '/finance/analytics/top-services', (ctx) => data(db.services.slice(0, Number(ctx.query.get('limit')) || 5).map((s, i) => ({
    name: s.name, count: 12 - i, revenue: s.default_price * (12 - i),
  }))))
  route('GET', '/finance/analytics/daily-transactions', (ctx) => {
    const year = Number(ctx.query.get('year')) || 2026
    const month = Number(ctx.query.get('month')) || 3
    return data(Array.from({ length: 5 }, (_, i) => ({ day: i + 1, date: `${year}-${pad(month, 2)}-${pad(i + 1, 2)}`, income: 3000 + i * 250, expenses: 400 + i * 50 })))
  })
  route('GET', '/finance/analytics/outstanding-balances', () => {
    const owing = db.patients.filter((p) => p.outstanding_balance > 0)
    return data({ patients: owing.map((p) => ({ name: p.name, balance: p.outstanding_balance })), total: owing.reduce((sum, p) => sum + p.outstanding_balance, 0) })
  })
  route('GET', '/finance/analytics/payment-methods', () => data([{ name: 'Cash', value: 9000 }, { name: 'Card', value: 14000 }]))
  route('GET', '/finance/analytics/revenue-by-dentist', () => data([{ name: 'Dr. Sana Okafor', count: 18, revenue: 31000 }]))
  route('GET', '/finance/reports/monthly', (ctx) => data({
    year: Number(ctx.query.get('year')) || 2026, month: Number(ctx.query.get('month')) || 3, totalIncome: 6200, totalExpenses: 800, totalTransfers: 2000, netIncome: 5400,
    incomeByCategory: { treatment: 6200 }, expensesByCategory: { supplies: 800 },
  }))
  route('GET', '/finance/reports/daily', (ctx) => data({
    date: ctx.query.get('date') ?? ANCHOR_DATE, totalIncome: 6200, totalExpenses: 800, totalTransfers: 2000, netIncome: 5400, totalBalance: 60500,
    accounts: db.finance.accounts, accountBreakdown: [],
    paymentMethodBreakdown: [{ method: 'cash', label: 'Cash', amount: 5000, count: 1 }, { method: 'card', label: 'Card', amount: 1200, count: 1 }],
  }))
}

export function createOpenmouth() {
  const db = seedDatabase()
  const [profile] = db.profiles
  const [firstPatient] = db.patients
  const params = { id: firstPatient.id, token: 'synthetic-token' }
  const routes = []
  const route = (method, pattern, handler) => routes.push({ method, match: compile(pattern), handler })

  const nextId = (kind) => {
    db.counters[kind] = (db.counters[kind] ?? 100) + 1
    return makeId(kind, db.counters[kind])
  }
  const stampNew = () => ({ organization_id: ORG_ID, created_at: ANCHOR_TIME, inserted_at: ANCHOR_TIME, updated_at: ANCHOR_TIME })

  const collection = (path, kind, rows, options = {}) => {
    const find = (id) => rows().find((row) => row.id === id)
    const filter = options.filter ?? ((all) => all)
    route('GET', path, (ctx) => listOf(filter(rows(), ctx.query)))
    route('GET', `${path}/:id`, (ctx) => {
      const row = find(ctx.params.id)
      return row ? data(row) : notFound(kind)
    })
    route('POST', path, (ctx) => {
      const row = { id: nextId(kind), ...stampNew(), ...options.defaults?.(ctx), ...ctx.body }
      rows().push(row)
      return ok({ data: row, error: null }, 201)
    })
    route('PATCH', `${path}/:id`, (ctx) => {
      const row = find(ctx.params.id)
      if (!row) return notFound(kind)
      Object.assign(row, ctx.body)
      return data(row)
    })
    route('DELETE', `${path}/:id`, (ctx) => {
      const array = rows()
      const index = array.findIndex((row) => row.id === ctx.params.id)
      if (index < 0) return notFound(kind)
      array.splice(index, 1)
      return ok({ success: true, error: null })
    })
  }

  const api = { db, profile, route, collection, nextId, stampNew }
  registerCoreRoutes(api)
  registerPatientAndClinicalRoutes(api)
  registerSchedulingAndOperationsRoutes(api)
  registerFinanceRoutes(api)

  const scenarios = buildOpenmouthScenarios()

  return {
    params,
    scenarios,
    respond(method, target, body) {
      const parsed = parseTarget(target)
      if (!parsed.ok) return parsed.error
      const { path, query } = parsed
      const verb = method.toUpperCase()
      for (const entry of routes) {
        if (entry.method !== verb) continue
        const matched = entry.match(path)
        if (matched) return clone(entry.handler({ params: matched, query, body: isRecord(body) ? clone(body) : {} }))
      }
      return unsupported(verb, path)
    },
  }
}

const PATIENT_VISITS_PATH_RE = /^\/dashboard\/patients\/[^/]+\/visits$/

function buildOpenmouthScenarios() {
  return [
    {
      name: 'visit-treatment-plan-payments',
      once: true,
      match: (routePath) => PATIENT_VISITS_PATH_RE.test(routePath),
      async run({ page, capture, recordGap }) {
        const newVisitBtn = page.getByRole('button', { name: 'New Visit' }).first()
        await newVisitBtn.waitFor({ state: 'visible', timeout: 5_000 })
        await newVisitBtn.click()

        const dialog = page.getByRole('dialog').first()
        await dialog.waitFor({ state: 'visible', timeout: 5_000 })
        await dialog.getByLabel('Chief Complaint *').fill('Routine checkup')
        await dialog.getByRole('button', { name: 'Create Draft & Continue' }).click()

        const paymentHeader = dialog.getByText('Treatment Plans & Payments').first()
        await paymentHeader.waitFor({ state: 'visible', timeout: 5_000 })
        await paymentHeader.scrollIntoViewIfNeeded()
        await paymentHeader.click()

        const amountInput = dialog.locator('input[id^="plan-payment-amount-"]').first()
        await amountInput.waitFor({ state: 'visible', timeout: 5_000 })
        await amountInput.evaluate((el) => el.scrollIntoView({ block: 'center' }))

        const shot = await capture('visit-treatment-plan-payments')
        if (!shot) {
          recordGap('visit-treatment-plan-payments scenario did not capture screenshot')
        }
        await page.keyboard.press('Escape')
      },
    },
  ]
}
