import { test } from "node:test";
import assert from "node:assert/strict";
import astro, { runAstroAislop } from "../dist/astro.js";
import expo from "../dist/expo.js";
import { createAislopNuxtModule } from "../dist/nuxt.js";
import sveltekit from "../dist/sveltekit.js";
import vite, { createViteAislopScripts } from "../dist/vite.js";

test("frameworks hand off to the native CLI only when enabled", async () => {
  const calls = [];
  const runner = (request) => {
    calls.push(request);
    return { command: request.bin, args: request.args, exitCode: 0, signal: null, skipped: false };
  };
  assert.equal((await runAstroAislop({runner})).skipped, true);
  await astro({enabled: true, runner}).hooks["astro:build:start"]();
  await vite({enabled: true, runner}).closeBundle();
  await sveltekit({enabled: true, runner}).closeBundle();
  const hooks = [];
  createAislopNuxtModule({enabled: true, runner}).setup({}, {hook: (name, callback) => hooks.push({name, callback})});
  assert.equal(hooks[0].name, "build:before");
  await hooks[0].callback();

  assert.deepEqual(calls.map(({framework}) => framework), ["astro", "vite", "sveltekit", "nuxt"]);
  assert.ok(calls.every(({bin, args}) => bin === "aisloprust" && args[0] === "ci"));
  assert.equal(createViteAislopScripts()["aisloprust:scan"], "aisloprust scan");
  assert.equal(expo({extra:{custom:1}}).extra.aislop.command, "aisloprust ci");
});

test("configured command failures are reported", async () => {
  await assert.rejects(runAstroAislop({
    enabled: true, command: "scan",
    runner: ({bin,args}) => ({command:bin,args,exitCode:1,signal:null,skipped:false}),
  }), /failed for astro/);
  await assert.rejects(runAstroAislop({enabled: true, bin: "aisloprust-command-not-found"}), /ENOENT/);
});
