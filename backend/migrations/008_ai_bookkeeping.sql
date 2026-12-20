-- A user message is the idempotency key and owner of one booking batch.
-- Clearing chat history drops pending drafts, never posted ledger entries.
ALTER TABLE chat_messages ADD COLUMN booking JSONB, ADD COLUMN ledger_links JSONB;
ALTER TABLE transactions ADD COLUMN revision BIGINT NOT NULL DEFAULT 1;

CREATE TABLE ai_merchant_rules (
    id UUID PRIMARY KEY DEFAULT uuid_generate_v4(),
    family_id UUID NOT NULL REFERENCES families(id) ON DELETE CASCADE,
    merchant VARCHAR(100) NOT NULL CHECK (btrim(merchant) <> ''),
    type VARCHAR(10) NOT NULL CHECK (type IN ('income', 'expense')),
    category_id UUID NOT NULL REFERENCES categories(id) ON DELETE CASCADE,
    subcategory_id UUID REFERENCES subcategories(id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX ai_merchant_rules_match ON ai_merchant_rules (family_id, type, lower(merchant));
