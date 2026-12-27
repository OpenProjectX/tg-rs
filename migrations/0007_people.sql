ALTER TABLE accounts
 ADD COLUMN directory_active boolean NOT NULL DEFAULT true,
 ADD COLUMN handle text NOT NULL DEFAULT '',
 ADD COLUMN work_email text NOT NULL DEFAULT '',
 ADD COLUMN department text NOT NULL DEFAULT '',
 ADD COLUMN job_title text NOT NULL DEFAULT '';
CREATE INDEX directory_page ON accounts(issuer,id) WHERE enabled AND directory_active;
CREATE INDEX directory_handle ON accounts(issuer,lower(handle)) WHERE enabled AND directory_active;
