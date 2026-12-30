mod chord;
mod chord_ephemeral;
mod chord_reactor;
mod conformance;
mod things_access;
mod things_control;
mod things_text;

use conformance::{cases_batches, cases_core, cases_documents, cases_tasks_subs, fuzzer, sqlite_extras};

const CONFORMANCE_CASES: &[(&str, fn())] = &[
    ("01_reserves_root_id", cases_core::case_01_reserves_root_id),
    (
        "02_commit_receipt_once_before_resolve",
        cases_core::case_02_commit_receipt_once_before_resolve,
    ),
    (
        "03_mixed_table_atomicity_and_rollback",
        cases_core::case_03_mixed_table_atomicity_and_rollback,
    ),
    (
        "04_detaches_writes_and_reads",
        cases_core::case_04_detaches_writes_and_reads,
    ),
    (
        "05_prototype_like_json_keys",
        cases_core::case_05_prototype_like_json_keys,
    ),
    (
        "06_entries_out_of_id_order",
        cases_core::case_06_entries_out_of_id_order,
    ),
    (
        "07_entry_cursor_below_last_after_newer_commit",
        cases_core::case_07_entry_cursor_below_last_after_newer_commit,
    ),
    (
        "08_paginates_conversations_ascending",
        cases_core::case_08_paginates_conversations_ascending,
    ),
    (
        "09_filters_conversations_by_owner_edges",
        cases_core::case_09_filters_conversations_by_owner_edges,
    ),
    (
        "10_deep_fork_history_and_head_markers",
        cases_core::case_10_deep_fork_history_and_head_markers,
    ),
    (
        "11_bidirectional_scan_and_cursor_order_check",
        cases_core::case_11_bidirectional_scan_and_cursor_order_check,
    ),
    (
        "12_task_replacement_and_filtered_scans",
        cases_tasks_subs::case_12_task_replacement_and_filtered_scans,
    ),
    (
        "13_owners_and_waiting_completing_scans",
        cases_tasks_subs::case_13_owners_and_waiting_completing_scans,
    ),
    (
        "14_stores_and_scans_sleeping_tasks",
        cases_tasks_subs::case_14_stores_and_scans_sleeping_tasks,
    ),
    (
        "15_round_trips_signals_any_waits_and_wakes",
        cases_tasks_subs::case_15_round_trips_signals_any_waits_and_wakes,
    ),
    (
        "16_submission_request_id_per_conversation",
        cases_tasks_subs::case_16_submission_request_id_per_conversation,
    ),
    (
        "17_passive_write_submissions",
        cases_tasks_subs::case_17_passive_write_submissions,
    ),
    (
        "18_continue_submissions",
        cases_tasks_subs::case_18_continue_submissions,
    ),
    (
        "19_rewindable_docs_and_half_open_incarnations",
        cases_documents::case_19_rewindable_docs_and_half_open_incarnations,
    ),
    (
        "20_long_document_tails_and_root_replacement",
        cases_documents::case_20_long_document_tails_and_root_replacement,
    ),
    (
        "21_copies_stored_bases_and_rejects_ambiguous_sources",
        cases_documents::case_21_copies_stored_bases_and_rejects_ambiguous_sources,
    ),
    (
        "22_version_transitions_and_current_only_historical_rejection",
        cases_documents::case_22_version_transitions_and_current_only_historical_rejection,
    ),
    (
        "23_logical_addresses_and_exact_scope_scans",
        cases_documents::case_23_logical_addresses_and_exact_scope_scans,
    ),
    (
        "24_document_lifecycle_atomicity_and_empty_lifetime",
        cases_documents::case_24_document_lifecycle_atomicity_and_empty_lifetime,
    ),
    (
        "25_refuses_create_and_change_same_doc_either_order",
        cases_documents::case_25_refuses_create_and_change_same_doc_either_order,
    ),
    (
        "26_rolls_back_records_and_indexes_on_document_failure",
        cases_documents::case_26_rolls_back_records_and_indexes_on_document_failure,
    ),
    (
        "27_global_id_namespace_and_exhaustion",
        cases_batches::case_27_global_id_namespace_and_exhaustion,
    ),
    (
        "28_multi_batch_ordered_commits_with_seqs",
        cases_batches::case_28_multi_batch_ordered_commits_with_seqs,
    ),
    (
        "29_multi_batch_partial_prefix_before_first_refused",
        cases_batches::case_29_multi_batch_partial_prefix_before_first_refused,
    ),
    (
        "30_refuses_later_malformed_batch_keeping_prefix",
        cases_batches::case_30_refuses_later_malformed_batch_keeping_prefix,
    ),
    (
        "31_resolves_batched_copy_against_earlier_batches",
        cases_batches::case_31_resolves_batched_copy_against_earlier_batches,
    ),
    (
        "32_rejects_every_operation_after_close",
        cases_batches::case_32_rejects_every_operation_after_close,
    ),
];

#[test]
fn all_32_d5c6ac06_conformance_cases_pass_on_memory_and_sqlite() {
    assert_eq!(CONFORMANCE_CASES.len(), 32);
    for (_, run) in CONFORMANCE_CASES {
        run();
    }
}

#[test]
fn sqlite_downgrade_refusal_never_resets_db() {
    sqlite_extras::downgrade_refusal_never_resets_db();
}

#[test]
fn sqlite_v2_to_v3_migration_and_surrogate_rejection() {
    sqlite_extras::migrates_v2_json_indexed_strings_to_v3_and_rejects_lone_surrogate();
}

#[test]
fn sqlite_plain_text_indexed_string_validation() {
    sqlite_extras::plain_text_indexed_string_validation();
}

#[test]
fn sqlite_consistent_backup_snapshot_and_binary_assets() {
    sqlite_extras::consistent_backup_snapshot_and_binary_usage_roundtrip();
}

#[test]
fn sqlite_durable_storage_port_matches_gate_b_vectors() {
    sqlite_extras::durable_storage_port_matches_gate_b_vectors();
}

#[test]
fn sqlite_table_prefix_isolation_and_validation() {
    sqlite_extras::table_prefix_isolation_and_invalid_prefix_rejection();
}

#[test]
fn differential_stateful_property_fuzzer_15000_ops_50_seeds() {
    fuzzer::run_differential_property_fuzzer();
}

#[test]
fn chord_store_schema_v4_and_downgrade_refusal() {
    chord::schema_rows::store_schema_v4_tables_indexes_and_downgrade_refusal();
}

#[test]
fn chord_fingerprints_identifiers_and_host_index_rules() {
    chord::schema_rows::fingerprints_identifiers_and_host_index_rules();
}

#[test]
fn chord_typed_rows_crud_nul_indexes_and_backup() {
    chord::schema_rows::typed_rows_crud_nul_rejection_indexes_and_backup();
}

#[test]
fn chord_interrupted_migration_resume_matches_uninterrupted_row_for_row() {
    chord::migrations::interrupted_migration_resume_matches_uninterrupted_row_for_row();
}

#[test]
fn chord_fingerprint_drift_downgrade_and_preflight_refusals() {
    chord::migrations::fingerprint_drift_downgrade_and_preflight_refusals();
}

#[test]
fn chord_update_step_ddl_edits_and_full_disk_rollback() {
    chord::migrations::update_step_ddl_edits_and_full_disk_rollback();
}

#[test]
fn chord_document_lifecycle_lineage_concurrency_and_hosts() {
    chord::documents::document_lifecycle_lineage_optimistic_concurrency_and_hosts();
}

#[test]
fn chord_stateful_property_fuzzer_15000_ops_60_seeds() {
    chord::fuzzer::run_chord_stateful_property_fuzzer();
}

#[test]
fn chord_reactor_d5c6ac06_golden_vectors() {
    chord_reactor::golden_vectors::verify_d5c6ac06_golden_vectors();
}

#[test]
fn chord_reactor_loopback_ws_slow_consumer_resnapshot_and_compression() {
    chord_reactor::reactor_sync::loopback_ws_slow_consumer_resnapshot_and_compression();
}

#[test]
fn chord_reactor_calls_dedup_cancellation_streams_refusals_and_ws_guards() {
    chord_reactor::reactor_sync::calls_dedup_cancellation_streams_refusals_and_ws_guards();
}

#[test]
fn chord_reactor_sqlite_backed_dependency_tracked_views() {
    chord_reactor::reactor_sync::sqlite_backed_dependency_tracked_reactive_views();
}

#[test]
fn chord_reactor_stateful_property_fuzzer_15600_ops_60_seeds() {
    chord_reactor::fuzzer::run_chord_reactor_property_fuzzer();
}

#[test]
fn chord_ephemeral_presence_ttl_teardown_and_zero_sqlite_writes() {
    chord_ephemeral::presence_events::presence_ttl_teardown_caps_and_zero_sqlite_writes();
}

#[test]
fn chord_ephemeral_event_bus_fifo_bound_at_and_backpressure() {
    chord_ephemeral::presence_events::event_bus_fifo_bound_at_gating_and_backpressure();
}

#[test]
fn chord_ephemeral_safe_files_nofollow_and_bounded_reader() {
    chord_ephemeral::files_attachments::safe_files_nofollow_containment_atomic_rename_and_bounded_reader();
}

#[test]
fn chord_ephemeral_attachments_hashing_limits_ranges_auth_and_gc() {
    chord_ephemeral::files_attachments::attachment_store_hashing_limits_ranges_auth_and_gc();
}

#[test]
fn chord_ephemeral_live_ws_presence_events_and_binary_attachments() {
    chord_ephemeral::live_ws::live_ws_presence_teardown_events_and_binary_attachment();
}

#[test]
fn chord_ephemeral_stateful_property_fuzzer_15000_ops_60_seeds() {
    chord_ephemeral::fuzzer::run_ephemeral_stateful_property_fuzzer();
}

#[test]
fn things_access_d5c6ac06_differential_vectors() {
    things_access::golden_vectors::verify_d5c6ac06_differential_vectors();
}

#[test]
fn things_access_elevations_close_outside_open_refusal_expiry_and_agent_ceiling() {
    things_access::world_elevations::elevations_close_outside_open_refusal_expiry_and_agent_ceiling();
}

#[test]
fn things_access_cycles_archive_restore_disabled_origin_groups_and_overrides() {
    things_access::world_elevations::cycles_archive_restore_disabled_origin_groups_and_overrides();
}

#[test]
fn things_access_stateful_property_fuzzer_15000_ops_60_seeds() {
    things_access::fuzzer::run_things_access_property_fuzzer();
}

#[test]
fn things_control_request_rules_and_form_schema_parity() {
    things_control::requests_and_elevations::request_rules_and_form_schema_parity();
}

#[test]
fn things_control_request_lifecycle_answers_deadlines_and_races() {
    things_control::requests_and_elevations::request_lifecycle_answers_deadlines_and_races();
}

#[test]
fn things_control_elevation_paths_atomic_close_outside_and_renewals() {
    things_control::requests_and_elevations::elevation_paths_atomic_close_outside_and_renewals();
}

#[test]
fn things_control_policy_compile_matchers_locks_and_workspace_dominance() {
    things_control::policy_and_moves_and_pulses::policy_compile_matchers_locks_and_workspace_dominance();
}

#[test]
fn things_control_moves_preview_persons_removed_and_pulses_parity() {
    things_control::policy_and_moves_and_pulses::moves_preview_persons_removed_and_pulses_parity();
}

#[test]
fn things_control_two_user_loopback_integration() {
    things_control::loopback_integration::two_user_control_plane_loopback_integration();
}

#[test]
fn things_control_stateful_property_fuzzer_16640_ops_64_seeds() {
    things_control::fuzzer::run_things_control_property_fuzzer();
}

#[test]
fn things_text_d5c6ac06_differential_vectors() {
    things_text::golden_vectors::verify_d5c6ac06_differential_vectors();
}

#[test]
fn things_text_two_client_100kib_loopback_disconnect_reconnect_and_fold() {
    things_text::loopback_integration::two_client_100kib_loopback_disconnect_reconnect_and_fold();
}

#[test]
fn things_text_stateful_property_fuzzer_16640_ops_64_seeds() {
    things_text::fuzzer::run_things_text_property_fuzzer();
}
