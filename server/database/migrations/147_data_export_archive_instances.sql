-- bootstrap-safe: additive
-- bootstrap-prepare: data-export-archive-base
-- Local attachment bytes and their source uploads belong to one durable
-- application instance. NULL keeps pre-migration exports fail-closed rather
-- than assigning them to whichever instance starts first.
ALTER TABLE data_exports ADD COLUMN archive_instance_id TEXT;
ALTER TABLE data_exports ADD COLUMN archive_owner_token TEXT;
ALTER TABLE data_export_archive_reservations ADD COLUMN instance_id TEXT;
CREATE INDEX IF NOT EXISTS idx_data_export_archive_instance_state
    ON data_export_archive_reservations(instance_id, state, lease_until);

-- Fence archive work left by the pre-instance implementation before new
-- processes start. Ready legacy rows stay unowned and cannot be served by a
-- node that merely happens to have a same-named file.
UPDATE data_exports
SET attachment_status = 'failed', attachment_error = 'instance_owner_unknown'
WHERE archive_instance_id IS NULL AND attachment_status IN ('pending','building');
UPDATE data_export_archive_reservations
SET state = 'abandoned', lease_until = NULL
WHERE instance_id IS NULL AND state = 'building';

-- Older binaries omit these columns. Do not let them create fresh local-only
-- work or publish an unowned archive during a rolling deployment.
CREATE TRIGGER IF NOT EXISTS trg_data_export_instance_required_insert
BEFORE INSERT ON data_exports
WHEN NEW.attachment_status IN ('pending','building')
  AND (NEW.archive_instance_id IS NULL OR NEW.archive_owner_token IS NULL
       OR NEW.archive_owner_token <> (NEW.archive_instance_id || ':' || NEW.id))
BEGIN
    SELECT RAISE(ABORT, 'data export archive instance is required');
END;
CREATE TRIGGER IF NOT EXISTS trg_data_export_instance_required_update
BEFORE UPDATE OF attachment_status, archive_instance_id ON data_exports
WHEN (NEW.attachment_status IN ('pending','building')
      AND (NEW.archive_instance_id IS NULL OR NEW.archive_owner_token IS NULL
           OR NEW.archive_owner_token <> (NEW.archive_instance_id || ':' || NEW.id)))
  OR (NEW.attachment_status = 'ready' AND OLD.attachment_status = 'building'
      AND (OLD.archive_instance_id IS NULL OR OLD.archive_owner_token IS NULL
           OR OLD.archive_owner_token <> (OLD.archive_instance_id || ':' || OLD.id)))
  OR (NEW.id <> OLD.id AND NEW.attachment_status IN ('pending','building')
      AND NEW.archive_owner_token = OLD.archive_owner_token)
BEGIN
    SELECT RAISE(ABORT, 'data export archive instance is required');
END;
CREATE TRIGGER IF NOT EXISTS trg_data_export_reservation_instance_required_insert
BEFORE INSERT ON data_export_archive_reservations
WHEN NEW.state = 'building' AND NEW.instance_id IS NULL
BEGIN
    SELECT RAISE(ABORT, 'archive reservation instance is required');
END;
CREATE TRIGGER IF NOT EXISTS trg_data_export_reservation_instance_required_update
BEFORE UPDATE ON data_export_archive_reservations
WHEN NEW.state = 'building' AND NEW.instance_id IS NULL
  OR (NEW.state = 'ready' AND OLD.state = 'building' AND OLD.instance_id IS NULL)
BEGIN
    SELECT RAISE(ABORT, 'archive reservation instance is required');
END;
