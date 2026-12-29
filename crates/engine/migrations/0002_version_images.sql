-- The exact image each published version of a pipeline runs (ARCHITECTURE.md
-- §17): written in the same statement as its `ImagePinned` event, and never
-- changed, so that a tag moved later does not change the version.
CREATE TABLE elrio_version_images (
  name     TEXT NOT NULL,
  version  TEXT NOT NULL,
  image    TEXT NOT NULL,            -- as the pipeline names it
  id       TEXT NOT NULL,            -- sha256:…
  platform TEXT NOT NULL,
  pull_ref TEXT,                     -- <repository>@sha256:…, if a registry has it
  seq      BIGINT NOT NULL REFERENCES elrio_catalogue_events (seq),
  PRIMARY KEY (name, version, image),
  FOREIGN KEY (name, version) REFERENCES elrio_catalogue (name, version)
);
