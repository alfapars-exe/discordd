import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import path from "node:path";
import vm from "node:vm";

function preloadMembers(): string[] {
  const exposed = new Map<string, object>();
  vm.runInNewContext(readFileSync(path.join(__dirname, "preload.js"), "utf8"), {
    exports: {},
    require: (name: string) => {
      if (name !== "electron") throw new Error(name);
      return {
        ipcRenderer: {},
        contextBridge: { exposeInMainWorld: (key: string, value: object) => { exposed.set(key, value); } },
      };
    },
  });
  assert.deepEqual([...exposed.keys()], ["electronAPI"]);
  return Object.keys(exposed.get("electronAPI")!);
}

function contractMembers(): string[] {
  const source = readFileSync(path.join(__dirname, "..", "client", "src", "platform", "desktopApi.ts"), "utf8").replace(/\r\n/g, "\n");
  const start = source.indexOf("export interface DesktopAPI {");
  assert.notEqual(start, -1, "DesktopAPI interface not found");
  const body = source.slice(start, source.indexOf("\n}", start));
  return [...body.matchAll(/^ {2}([A-Za-z0-9_]+)\??\s*[:(]/gm)].map(match => match[1]);
}

test("the preload exposes exactly the members of the DesktopAPI contract", () => {
  const preload = preloadMembers();
  const contract = contractMembers();
  assert.ok(contract.length > 0);
  assert.equal(new Set(contract).size, contract.length, "duplicate contract member");
  assert.deepEqual(preload.filter(name => !contract.includes(name)), [], "exposed by the preload but missing from DesktopAPI");
  assert.deepEqual(contract.filter(name => !preload.includes(name)), [], "declared in DesktopAPI but not exposed by the preload");
});
