-- Index-only migration. Existing ledger and configuration rows are preserved.
CREATE INDEX IF NOT EXISTS idx_transactions_family_page
    ON transactions (family_id, date DESC, time DESC, id);
CREATE INDEX IF NOT EXISTS idx_chat_messages_family_created
    ON chat_messages (family_id, created_at DESC);

-- Older releases could leave multiple active configs. Never choose a winner
-- during migration. All new activations also serialize on the family row.
DO $$
BEGIN
    IF NOT EXISTS (
        SELECT family_id FROM llm_configs WHERE is_active AND family_id IS NOT NULL
        GROUP BY family_id HAVING COUNT(*) > 1
    ) THEN
        CREATE UNIQUE INDEX IF NOT EXISTS llm_configs_one_active_per_family
            ON llm_configs (family_id) WHERE is_active;
    ELSE
        RAISE WARNING 'Multiple active LLM configs exist. Skipping unique index to preserve existing data.';
    END IF;
END $$;
