#!/usr/bin/env node
// Runs the kulube program of this computer's platform, which npm installed as one of this package's optional
// dependencies, with this command's arguments, and ends with its exit code.

"use strict";

const { spawnSync } = require("node:child_process");
const path = require("node:path");

const platforms = {
  "darwin-arm64": "@kulube/darwin-arm64",
  "linux-arm64": "@kulube/linux-arm64",
  "linux-x64": "@kulube/linux-x64",
  "win32-x64": "@kulube/win32-x64",
};

const key = `${process.platform}-${process.arch}`;
const name = platforms[key];
if (!name) {
  console.error(`kulube: there is no kulube for ${key}; it runs on ${Object.keys(platforms).join(", ")}`);
  process.exit(1);
}

let dir;
try {
  dir = path.dirname(require.resolve(`${name}/package.json`));
} catch {
  console.error(`kulube: ${name} is not installed; install kulube again without --no-optional (--omit=optional)`);
  process.exit(1);
}

const program = path.join(dir, "bin", process.platform === "win32" ? "kulube.exe" : "kulube");
const run = spawnSync(program, process.argv.slice(2), { stdio: "inherit", windowsHide: false });
if (run.error) {
  console.error(`kulube: cannot start ${program}: ${run.error.message}`);
  process.exit(1);
}
if (run.signal) {
  process.kill(process.pid, run.signal);
}
process.exit(run.status ?? 1);
