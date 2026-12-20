ALTER TABLE machines ADD COLUMN docker_pause_resume INTEGER NOT NULL DEFAULT 0 CHECK (docker_pause_resume IN (0,1));
