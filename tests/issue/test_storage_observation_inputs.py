from __future__ import annotations

from support._backend_checks import (
    DATABASE_FIELDS, MANUAL_FIXTURES, MIGRATION, OBSERVATION_DENIALS, PREFIX, STORAGE_FIELDS,
    case_fields, case_inputs,
)


def check_storage_observation_inputs():
    config = {name: name for name in STORAGE_FIELDS}
    for name in OBSERVATION_DENIALS | {MIGRATION}:
        values = case_fields(config, name)
        expected = DATABASE_FIELDS | MANUAL_FIXTURES if name == MIGRATION else {
            "POSTGRES_DSN", "POSTGRES_READER_DSN", "POSTGRES_BUILDER_DSN",
            "POSTGRES_TEST_DATABASE", "POSTGRES_SEMANTIC_STORE_ID",
        }
        if values != {PREFIX + key: PREFIX + key for key in expected} or case_inputs(None, config, values, name, ()):
            raise ValueError("受理观察或迁移用例收到了其他用途的输入")
