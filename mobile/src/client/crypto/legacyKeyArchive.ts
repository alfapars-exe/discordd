/** Stands in for legacyKeyArchive.ts: this app never had the old key database. */
import type {
  LegacyArchiveImportResult,
  LegacyArchiveInspection,
} from '../../../../client/src/crypto/legacyKeyArchive';

export async function inspectLegacyKeyArchive(): Promise<LegacyArchiveInspection> {
  return { status: 'none' };
}

export async function importLegacyKeyArchive(): Promise<LegacyArchiveImportResult> {
  return { success: false, code: 'not-eligible' };
}
