/**
 * The owner's side of the desktop updates; see implementation/desktop-move.md.
 *
 *   node scripts/update-signing.mjs keygen <folder outside the repository>
 *   node scripts/update-signing.mjs sign <hichat-setup.exe> <version> <private key>
 *
 * The program checks the signature with the public key it was built with
 * (crates/desktop/update-key.pub) before it runs an installer.
 */
import { createHash, createPrivateKey, createPublicKey, generateKeyPairSync, sign, verify } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, realpathSync, renameSync, statSync, writeFileSync } from "node:fs";
import { basename, dirname, join, relative, isAbsolute, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const APP = "net.hichat.app";
const repository = resolve(import.meta.dirname, "..");
const keyFile = join(repository, "crates", "desktop", "update-key.pub");

/** The 32 bytes the program needs, without the wrapping. */
export function publicLine(key) {
  return createPublicKey(key).export({ type: "spki", format: "der" }).subarray(-32).toString("base64");
}

export function createManifest(installer, version, privateKey) {
  if (!/^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/.test(version)) throw new Error(`Not a version: ${version}`);
  const key = createPrivateKey(privateKey);
  if (key.asymmetricKeyType !== "ed25519") throw new Error("Not an Ed25519 key.");
  const bytes = readFileSync(installer);
  const manifest = JSON.stringify({
    v: 1,
    app: APP,
    version,
    file: basename(installer),
    size: bytes.length,
    sha512: createHash("sha512").update(bytes).digest("base64"),
  });
  const signature = sign(null, Buffer.from(manifest), key);
  if (!verify(null, Buffer.from(manifest), createPublicKey(key), signature)) throw new Error("The signature is wrong.");
  return JSON.stringify({ manifest, signature: signature.toString("base64") });
}

function keygen(folder) {
  mkdirSync(folder, { recursive: true });
  const place = realpathSync(folder);
  const inside = relative(realpathSync(repository), place);
  if (!inside.startsWith("..") && !isAbsolute(inside)) {
    throw new Error("The private key must not be inside the repository.");
  }
  const { privateKey } = generateKeyPairSync("ed25519");
  const secret = join(place, "hichat-update-private.pem");
  // "wx": an existing key is never replaced.
  writeFileSync(secret, privateKey.export({ type: "pkcs8", format: "pem" }), { flag: "wx", mode: 0o600 });
  writeFileSync(join(place, "hichat-update-public.txt"), `${publicLine(privateKey)}\n`);
  console.log(`Private key: ${secret}
Keep it offline and keep a copy: without it nobody can ever update the installed programs again.
Public half, for crates/desktop/update-key.pub: ${publicLine(privateKey)}`);
}

function signRelease(installer, version, privateKeyFile) {
  if (!statSync(installer).isFile()) throw new Error(`No file: ${installer}`);
  const privateKey = readFileSync(privateKeyFile, "utf8");
  const configured = existsSync(keyFile)
    && readFileSync(keyFile, "utf8").split(/\r?\n/).find((line) => line.trim() && !line.startsWith("#"));
  if (configured && configured.trim() !== publicLine(privateKey)) {
    throw new Error("This is not the key in crates/desktop/update-key.pub; installed programs would refuse the update.");
  }
  if (!configured) console.warn("crates/desktop/update-key.pub has no key: no program can install this update.");
  const output = join(dirname(resolve(installer)), "update.json");
  writeFileSync(`${output}.tmp`, createManifest(installer, version, privateKey));
  renameSync(`${output}.tmp`, output);
  console.log(output);
}

if (process.argv[1] && realpathSync(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [command, ...args] = process.argv.slice(2);
  if (command === "keygen" && args.length === 1) keygen(args[0]);
  else if (command === "sign" && args.length === 3) signRelease(...args);
  else {
    console.error("keygen <folder outside the repository> | sign <hichat-setup.exe> <version> <private key>");
    process.exitCode = 2;
  }
}
