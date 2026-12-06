ALTER TABLE jobs ADD COLUMN workload_action TEXT;
ALTER TABLE jobs ADD COLUMN workload_template TEXT;
ALTER TABLE machines ADD COLUMN docker_templates TEXT NOT NULL DEFAULT '[]';
