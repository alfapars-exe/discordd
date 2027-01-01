/**
 * File Encryption — E2EE file encrypt/decrypt.
 *
 * Each file gets a random AES-256-GCM key. Encrypted file is uploaded
 * to server, key is included in the E2EE message payload (server never sees it).
 */

import { toBase64 } from "./signalProtocol";
import { readBoundedResponse } from "../utils/readBoundedResponse";

// ──────────────────────────────────
// Types
// ──────────────────────────────────

/** Encrypted file metadata, included in the E2EE message payload. */
export type EncryptedFileMeta = {
  /** AES-256-GCM key (base64, 32 bytes) */
  key: string;
  /** Initialization vector (base64, 12 bytes) */
  iv: string;
  /** Original filename */
  filename: string;
  /** Original MIME type */
  mimeType: string;
  /** Original file size (bytes) */
  originalSize: number;
  /** SHA-256 hash of original file (hex) — integrity check */
  digest: string;
};

export type EncryptedFileResult = {
  /** Encrypted file blob (for server upload) */
  encryptedBlob: Blob;
  /** File metadata (for message payload) */
  meta: EncryptedFileMeta;
};

// ──────────────────────────────────
// Render-safe MIME sanitization
// ──────────────────────────────────

/**
 * MIME types a decrypted attachment is allowed to keep once it becomes a blob.
 *
 * Protocol invariant: `EncryptedFileMeta.mimeType` is SENDER-controlled. It is
 * copied from `File.type` in the sender's browser and travels inside the
 * encrypted payload, so the server — which by design cannot read the
 * ciphertext — never sniffs or validates it. Whatever type reaches
 * `new File(...)` becomes the type of the `blob:` URL the UI mints, and
 * `blob:` URLs inherit the ORIGIN of the document that created them. A
 * sender claiming `image/svg+xml` or `text/html` would therefore get
 * attacker-authored markup executed under our own origin, with reach into the
 * session token and the IndexedDB E2EE key material
 * (pentest 2026-07-26, finding M-10).
 *
 * Only inert raster formats are listed. `image/svg+xml` is deliberately
 * ABSENT: SVG is a scriptable document format, not a picture — re-adding it
 * re-opens the stored-XSS hole. This mirrors the same deliberate omission in
 * `utils/fileValidation.ts`'s EXTENSION_TO_MIME map.
 */
const RENDER_SAFE_MIME_TYPES: ReadonlySet<string> = new Set([
  "image/png",
  "image/jpeg",
  "image/gif",
  "image/webp",
  "image/bmp",
  "image/avif",
]);

/** Type assigned to every attachment whose claimed MIME is not render-safe. */
const NON_RENDERABLE_MIME_TYPE = "application/octet-stream";

/**
 * Map a sender-claimed MIME type onto the render-safe allowlist.
 *
 * Matching is done on the bare `type/subtype` (any `; charset=…` parameters
 * are dropped) and the value returned is the normalized ALLOWLIST entry — the
 * sender's own string is never echoed back into a blob type. Anything off the
 * list collapses to `application/octet-stream`, which browsers download
 * rather than render.
 */
export function sanitizeAttachmentMimeType(claimedMimeType: string): string {
  const bare = claimedMimeType.split(";", 1)[0].trim().toLowerCase();
  return RENDER_SAFE_MIME_TYPES.has(bare) ? bare : NON_RENDERABLE_MIME_TYPE;
}

/**
 * Whether an attachment may be rendered inline as an image.
 *
 * Call sites MUST use this instead of `meta.mimeType.startsWith("image/")`:
 * that prefix test accepts `image/svg+xml`, which is precisely the bypass
 * M-10 exploited to reach the inline/open-in-tab branch.
 */
export function isRenderableImageMime(claimedMimeType: string): boolean {
  return RENDER_SAFE_MIME_TYPES.has(sanitizeAttachmentMimeType(claimedMimeType));
}

// ──────────────────────────────────
// File Encryption
// ──────────────────────────────────

/**
 * Hard upper bound on file size for the current single-shot encrypt path.
 *
 * Web Crypto's AES-GCM requires the complete plaintext upfront (the auth
 * tag covers the whole input), so we end up holding plaintext + ciphertext
 * in RAM simultaneously. At 100MB+ this routinely OOMs the renderer in
 * Chromium and silently kills the tab — the user gets a "Aw, snap!" with
 * no idea their attempted upload was the cause.
 *
 * We refuse anything above 64MB with a clear error so the failure mode is
 * a friendly toast instead of a tab crash. Self-hosters who raise the
 * server-side UPLOAD_MAX_SIZE beyond this will need the chunked-streaming
 * encrypt refactor (tracked as a follow-up — design notes in audit plan
 * H14): AES-GCM-SIV with per-chunk nonces, or age-style STREAM
 * construction over AES-256-GCM with sequential chunk IDs in the AAD.
 */
const SINGLE_SHOT_MAX_BYTES = 64 * 1024 * 1024; // 64 MB

/** Encrypt a file with AES-256-GCM. Generates random key + IV, computes SHA-256 hash. */
export async function encryptFile(file: File): Promise<EncryptedFileResult> {
  if (file.size > SINGLE_SHOT_MAX_BYTES) {
    throw new Error(
      `File ${file.name} is too large for E2EE encryption ` +
        `(${(file.size / 1024 / 1024).toFixed(1)}MB > ` +
        `${SINGLE_SHOT_MAX_BYTES / 1024 / 1024}MB limit). ` +
        `Streaming encryption is not yet implemented — split the file or ` +
        `disable E2EE for this upload.`,
    );
  }

  // Random AES-256 key and 12-byte IV
  const fileKey = crypto.getRandomValues(new Uint8Array(32));
  const fileIV = crypto.getRandomValues(new Uint8Array(12));

  // Read file contents
  const plaintext = new Uint8Array(await file.arrayBuffer());

  // SHA-256 hash for integrity check
  const hashBuffer = await crypto.subtle.digest("SHA-256", plaintext as BufferSource);
  const hashHex = Array.from(new Uint8Array(hashBuffer))
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");

  // Encrypt with AES-256-GCM
  const cryptoKey = await crypto.subtle.importKey(
    "raw",
    fileKey as BufferSource,
    "AES-GCM",
    false,
    ["encrypt"]
  );

  const encrypted = await crypto.subtle.encrypt(
    { name: "AES-GCM", iv: fileIV },
    cryptoKey,
    plaintext as BufferSource
  );

  return {
    encryptedBlob: new Blob([encrypted], {
      type: "application/octet-stream",
    }),
    meta: {
      key: toBase64(fileKey),
      iv: toBase64(fileIV),
      filename: file.name,
      mimeType: file.type || "application/octet-stream",
      originalSize: file.size,
      digest: hashHex,
    },
  };
}

/** Download and decrypt an encrypted file. Verifies SHA-256 integrity. */
export async function decryptFile(
  url: string,
  meta: EncryptedFileMeta,
  options?: {signal?:AbortSignal;maxBytes?:number}
): Promise<File> {
  // Download encrypted file. `credentials: "include"` is required in the
  // Electron/Capacitor shells, where the upload host is a different origin and
  // the default credentials mode would drop the `hichat_media` auth cookie.
  const response = await fetch(url, { credentials: "include",...(options?.signal?{signal:options.signal}:{}),...(options?.maxBytes?{redirect:"error" as const}:{}) });
  if (!response.ok) {
    throw new Error(`Failed to download encrypted file: HTTP ${response.status}`);
  }

  const encryptedData = options?.maxBytes ? await readBoundedResponse(response,options.maxBytes,options.signal) : await response.arrayBuffer();
  if(options?.signal?.aborted)throw new Error("media_analysis_cancelled");

  // Decrypt with AES-256-GCM
  const fileKey = fromBase64(meta.key);
  const fileIV = fromBase64(meta.iv);

  const cryptoKey = await crypto.subtle.importKey(
    "raw",
    fileKey as BufferSource,
    "AES-GCM",
    false,
    ["decrypt"]
  );

  const decrypted = await crypto.subtle.decrypt(
    { name: "AES-GCM", iv: fileIV as BufferSource },
    cryptoKey,
    encryptedData
  );

  // SHA-256 integrity check
  const hashBuffer = await crypto.subtle.digest("SHA-256", decrypted);
  const hashHex = Array.from(new Uint8Array(hashBuffer))
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");

  if (hashHex !== meta.digest) {
    throw new Error(
      `File integrity check failed: expected ${meta.digest}, got ${hashHex}`
    );
  }

  // Create File object. The sender's claimed type must NOT survive into the
  // blob — see sanitizeAttachmentMimeType (pentest 2026-07-26, finding M-10).
  // `meta.mimeType` itself is left untouched: it stays in the payload for
  // callers that merely display it, it just never becomes a blob type.
  return new File([decrypted], meta.filename, {
    type: sanitizeAttachmentMimeType(meta.mimeType),
  });
}

// ──────────────────────────────────
// Internal Helpers
// ──────────────────────────────────

/** base64 → Uint8Array. Local copy to avoid circular dependency with signalProtocol. */
function fromBase64(b64: string): Uint8Array {
  const binary = atob(b64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}
