-- Existing read and append-only tokens must never gain edit/delete access.
ALTER TABLE mcp_tokens
    ADD COLUMN can_manage BOOLEAN NOT NULL DEFAULT FALSE,
    ADD CONSTRAINT mcp_manage_requires_create CHECK (NOT can_manage OR can_create);

-- Linked gifts share the transaction revision. Older, unlinked gifts need
-- their own version to guard read/modify/write and deletion previews.
ALTER TABLE social_gifts ADD COLUMN revision BIGINT NOT NULL DEFAULT 1;
