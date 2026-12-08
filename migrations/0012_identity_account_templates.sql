ALTER TABLE operators ADD COLUMN account_template TEXT
    CHECK (account_template IS NULL OR (account_template IN ('family','guest') AND role='member')
        OR (account_template IN ('owner','administrator') AND role='admin'));
