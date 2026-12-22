-- The tables of a context, under the default context's names, as this version creates them.
-- Each published minor version keeps its file. The test that compares this one with
-- `create_context_tables` writes it when LAMPORT_WRITE_TABLES is set. Once the version is
-- published, a change here also needs an upgrade: see UPGRADE.md.

CREATE TABLE "lamport_head" (
    single boolean PRIMARY KEY DEFAULT true CHECK (single),
    next_position bigint NOT NULL CHECK (next_position >= 0)
);

INSERT INTO "lamport_head" (next_position) VALUES (0);

CREATE TABLE "lamport_events" (
    position bigint PRIMARY KEY,
    name text NOT NULL,
    payload json NOT NULL,
    tags jsonb NOT NULL,
    actor text,
    correlation text,
    causation text,
    causation_id bigint,
    trace text,
    recorded_at timestamptz NOT NULL,
    reference uuid
);

CREATE INDEX ON "lamport_events" (name, position);

CREATE INDEX ON "lamport_events" (reference) WHERE reference IS NOT NULL;

CREATE TABLE "lamport_tags" (
    key text NOT NULL,
    value text NOT NULL,
    position bigint NOT NULL,
    PRIMARY KEY (key, value, position)
);

CREATE TABLE "lamport_append_receipts" (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    actor text,
    append_id text NOT NULL,
    first_position bigint NOT NULL,
    next_position bigint NOT NULL,
    written_at timestamptz NOT NULL,
    UNIQUE NULLS NOT DISTINCT (actor, append_id)
);

CREATE INDEX ON "lamport_append_receipts" (written_at);

CREATE TABLE "lamport_personal_tags" (
    key text NOT NULL,
    value text NOT NULL,
    position bigint NOT NULL,
    subject_key text NOT NULL,
    subject_value text NOT NULL,
    PRIMARY KEY (key, value, position, subject_key, subject_value)
);

CREATE INDEX ON "lamport_personal_tags" (subject_key, subject_value);

CREATE TABLE "lamport_commands" (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    actor text,
    idempotency_key text NOT NULL,
    name text NOT NULL,
    payload json NOT NULL,
    correlation text,
    log_context json NOT NULL,
    trace text,
    trace_state text,
    status text NOT NULL CHECK (status IN ('pending', 'done', 'rejected', 'dead')),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    claims integer NOT NULL DEFAULT 0 CHECK (claims >= 0),
    available_at timestamptz NOT NULL,
    locked_until timestamptz,
    last_error text,
    result json,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    reference uuid,
    UNIQUE NULLS NOT DISTINCT (actor, idempotency_key)
);

CREATE INDEX ON "lamport_commands" (reference) WHERE reference IS NOT NULL;

CREATE INDEX ON "lamport_commands" (available_at, id) WHERE status = 'pending';

CREATE INDEX ON "lamport_commands" (updated_at) WHERE status IN ('done', 'rejected');

CREATE TABLE "lamport_dead_letters" (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    command_id bigint NOT NULL UNIQUE REFERENCES "lamport_commands" (id) ON DELETE CASCADE,
    attempts integer NOT NULL CHECK (attempts >= 0),
    error text NOT NULL,
    failed_at timestamptz NOT NULL
);

CREATE TABLE "lamport_checkpoints" (
    processor text PRIMARY KEY,
    position bigint NOT NULL CHECK (position >= 0)
);

CREATE TABLE "lamport_parked" (
    processor text NOT NULL,
    position bigint NOT NULL CHECK (position >= 0),
    tag_key text NOT NULL,
    tag_values text[] NOT NULL CHECK (cardinality(tag_values) > 0),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    error text,
    retry_at timestamptz,
    PRIMARY KEY (processor, position),
    CHECK ((attempts > 0) = (error IS NOT NULL) AND (error IS NULL) = (retry_at IS NULL))
);

CREATE TABLE "lamport_snapshots" (
    key bytea PRIMARY KEY CHECK (octet_length(key) = 32),
    command text NOT NULL,
    version bigint NOT NULL CHECK (version >= 0),
    criteria jsonb NOT NULL,
    head bigint NOT NULL CHECK (head >= 0),
    state json NOT NULL,
    written_at timestamptz NOT NULL
);

CREATE INDEX ON "lamport_snapshots" (written_at);

CREATE TABLE "lamport_personal" (
    reference uuid NOT NULL,
    subject_key text NOT NULL,
    subject_value text NOT NULL,
    fields json,
    written_at timestamptz NOT NULL,
    PRIMARY KEY (reference, subject_key)
);

CREATE INDEX ON "lamport_personal" (subject_key, subject_value);

CREATE TABLE "lamport_erasures" (
    subject_key text NOT NULL,
    subject_value text NOT NULL,
    erased_at timestamptz NOT NULL,
    announced_at timestamptz,
    PRIMARY KEY (subject_key, subject_value)
);
