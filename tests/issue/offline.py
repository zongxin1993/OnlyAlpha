def reject(reason, fn, *args, **kw):
    try:
        fn(*args, **kw)
    except ValueError as error:
        if reason in str(error):
            return
        raise
    raise ValueError(f"离线反例意外放行 {reason}")


def check_cargo_examples():
    """合成边界回归。只用临时原件，不触碰现场登记、引擎、实测构建或控制会话。"""
    from .test_development_handoff import check_development_handoff
    from .test_preparation_permissions import check_preparation_permissions
    from .test_cargo_build_selection import check_cargo_build_selection
    from .test_worker_probe_owner import check_worker_probe_owner
    from .test_preflight_pair_isolation import check_preflight_pair_isolation
    from .test_runtime_native_artifacts import check_runtime_native_artifacts
    from .test_preflight_case_fields import check_preflight_case_fields
    from .test_deployment_source_arguments import check_deployment_source_arguments
    from .test_storage_observation_inputs import check_storage_observation_inputs
    from .test_worker_group_selection import check_worker_group_selection
    from .test_worker_memory_readiness import check_readiness_requests
    from .test_cargo_artifact_discovery import check_cargo_artifact_discovery
    from .test_storage_takeover_selection import check_storage_takeover_selection
    from .test_cargo_library_selection import check_cargo_library_selection
    from .test_cargo_plugin_selection import check_cargo_plugin_selection
    from .test_cargo_deadline import check_cargo_deadline
    from .test_cargo_fault_trace import check_cargo_fault_trace

    check_development_handoff()
    check_preparation_permissions()
    check_cargo_build_selection()
    check_worker_probe_owner()
    check_preflight_pair_isolation()
    check_runtime_native_artifacts()
    check_preflight_case_fields()
    check_deployment_source_arguments()
    check_storage_observation_inputs()
    check_worker_group_selection()
    check_readiness_requests()
    check_cargo_artifact_discovery()
    check_storage_takeover_selection()
    check_cargo_library_selection()
    check_cargo_plugin_selection()
    check_cargo_deadline()
    check_cargo_fault_trace()
