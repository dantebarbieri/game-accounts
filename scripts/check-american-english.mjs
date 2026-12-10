import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";

const british = new RegExp(`^(?:${[
  "acknowledgements?|cancelled|cancelling",
  "(?:colour|behaviour|favour|flavour|honour|labour|neighbour|harbour|rumour|humour|armour|vapour|saviour)(?:s|ed|ing|ful|less|al|ally)?",
  "favourites?|centres?|centred|centring|metres?|kilometres?|litres?|theatres?|fibres?|grey(?:s|ed|ing)?",
  "(?:author|normal|serial|initial|optim|recogn|organ|synchron|priorit|custom|util|real|anonym|final|central|local|standard|penal|capital|summar|critic|apolog|civil|emphas|memor|vocal|amort|depriorit|destabil|demoral)is(?:e|ed|es|ing|ation|ations|able|er|ers)",
  "analys(?:e|ed|ing)|catalogues?|catalogued|cataloguing|defences?|offences?|licences?|practis(?:e|ed|es|ing)",
  "(?:travel|label|model|fuel|counsel)(?:led|ling|ler|lers)|programmes?|enrol(?:ment|ments)?|fulfil(?:s|ment|ments)?",
  "dialogues?|artefacts?|ageing|aluminium|cheques?|cosy|endeavours?|jewellery|judgements?|manoeuvres?|marvellous|moulds?|paralys(?:e|ed|ing)|ploughs?|pretences?|pyjamas?|sceptic(?:s|al|ally)?|tyres?|yoghurt",
].join("|")})$`, "i");
const words = text => (text.match(/[A-Z]?[a-z]+|[A-Z]+(?![a-z])/g) ?? []).filter(word => british.test(word));
const exceptions = new Map([
  ["server/Cargo.toml", ["danger-allow-state-serialisation"]],
  ["crates/game-accounts/tests/integration.rs", ["is_cancelled"]],
  ["packages/client/src/errors.ts", ["passkey_cancelled"]],
  ["packages/client/tests/errors.test.ts", ["passkey_cancelled"]],
]);
const excluded = /(?:^|\/)(?:vendor|vendored|node_modules|dist|target|target-linux)\//;
const generated = new Set(["Cargo.lock", "pnpm-lock.yaml", "server/static/symbol.js", "server/static/errors.js"]);
const checker = "scripts/check-american-english.mjs";
const violations = (file, line) => words((exceptions.get(file) ?? []).reduce((value, token) => value.replaceAll(token, ""), line));

assert.deepEqual(words("cancelledColour normalise behaviour"), ["cancelled", "Colour", "normalise", "behaviour"]);
assert.deepEqual(words("canceledColor firstPartyRequired Promise analysis organism"), []);
assert.deepEqual(violations("server/Cargo.toml", '["danger-allow-state-serialisation"] // cancelled'), ["cancelled"]);
assert.deepEqual(violations("packages/client/src/errors.ts", "passkey_cancelled: passkey_canceled"), []);

const files = execFileSync("git", ["ls-files", "-z"], { encoding: "utf8" }).split("\0").filter(Boolean);
let failures = 0;
for (const file of files) {
  if (file === checker || generated.has(file) || excluded.test(file)) continue;
  const text = readFileSync(file, "utf8");
  if (text.includes("\0")) continue;
  for (const [index, line] of text.split(/\r?\n/).entries()) {
    const matches = violations(file, line);
    if (!matches.length) continue;
    console.error(`${file}:${index + 1}: use American English: ${matches.join(", ")}`);
    failures++;
  }
}
if (failures) process.exitCode = 1;
else console.log("American English check passed (external APIs and legacy error-code aliases preserved).");
