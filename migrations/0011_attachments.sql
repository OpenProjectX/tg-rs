-- A composite references immutable, uploader-owned objects. No nested manifests.
ALTER TABLE files DROP CONSTRAINT files_size_check,
    ADD COLUMN parts text[],
    ADD COLUMN thumbnail text REFERENCES files(id),
    ADD CONSTRAINT files_size_check CHECK (size BETWEEN 1 AND 134217728),
    ADD CONSTRAINT files_parts_check CHECK (
      (parts IS NULL AND size<=8388608 AND thumbnail IS NULL)
      OR cardinality(parts) BETWEEN 1 AND 128);
