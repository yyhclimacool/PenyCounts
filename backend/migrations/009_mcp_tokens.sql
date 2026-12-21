-- Removing a membership revokes its tokens, including if the user rejoins later.
CREATE TABLE mcp_tokens (
    id UUID PRIMARY KEY DEFAULT uuid_generate_v4(),
    family_id UUID NOT NULL,
    user_id UUID NOT NULL,
    name VARCHAR(60) NOT NULL CHECK (btrim(name) <> ''),
    token_hash BYTEA NOT NULL UNIQUE,
    can_create BOOLEAN NOT NULL DEFAULT FALSE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL DEFAULT NOW() + INTERVAL '90 days',
    FOREIGN KEY (family_id, user_id) REFERENCES family_members (family_id, user_id) ON DELETE CASCADE
);
CREATE INDEX mcp_tokens_owner ON mcp_tokens (family_id, user_id, created_at DESC);
