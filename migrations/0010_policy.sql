-- Policy is managed by the organization administrator, never by the app.
CREATE TABLE organization_policy (
 issuer text PRIMARY KEY,
 allow_group_creation boolean NOT NULL DEFAULT true
);
