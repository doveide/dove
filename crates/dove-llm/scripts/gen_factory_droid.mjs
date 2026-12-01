#!/usr/bin/env node
// Regenerates `crates/dove-llm/src/providers/factory_droid.json`, the Factory
// Droid model registry, from a checkout of the upstream catalog (MIT; see
// `crates/dove-llm/THIRD_PARTY.md`): the roster seed rows
// (`packages/catalog/src/compat/rules.json`), each model's registry axes
// (`rules/providers/factory-droid.kdl`: upstream rotation, region upstreams
// and limits, effort ladder, account gates) and its wire
// (`rules/runtime/behavior.kdl` `api-routes provider="factory-droid"`).
//
//   node crates/dove-llm/scripts/gen_factory_droid.mjs <upstream checkout>
//
// The request dialect rules (the KDL's `on-api` / `on-upstream` blocks) are
// ported by hand in `src/providers/factory_droid.rs`.

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const checkout = process.argv[2];
if (!checkout) {
	console.error("usage: gen_factory_droid.mjs <upstream checkout>");
	process.exit(2);
}
const compat = path.join(checkout, "packages/catalog/src/compat");
const out = path.join(path.dirname(fileURLToPath(import.meta.url)), "../src/providers/factory_droid.json");

const rules = JSON.parse(fs.readFileSync(path.join(compat, "rules.json"), "utf8"));
const seed = rules.providers["factory-droid"].seed.models;
const strip = text => text.replace(/\/\/.*$/gm, "").replace(/\\\r?\n\s*/g, " ");
const kdl = strip(fs.readFileSync(path.join(compat, "rules/providers/factory-droid.kdl"), "utf8"));
const behavior = strip(fs.readFileSync(path.join(compat, "rules/runtime/behavior.kdl"), "utf8"));

const strings = text => [...text.matchAll(/"([^"]*)"/g)].map(match => match[1]);

/** The body of the `{ … }` block opening at `start` (balanced braces). */
function block(text, start) {
	let depth = 0;
	for (let i = start; i < text.length; i++) {
		if (text[i] === "{") depth++;
		else if (text[i] === "}" && --depth === 0) return text.slice(start + 1, i);
	}
	throw new Error("unbalanced block");
}

// Wire per model.
const routes = block(behavior, behavior.indexOf("{", behavior.indexOf('api-routes provider="factory-droid"')));
const wires = {};
for (const line of routes.split("\n")) {
	const route = line.match(/route "([^"]+)"(.*)/);
	if (!route) continue;
	for (const [, id] of route[2].matchAll(/exact="([^"]+)"/g)) wires[id] = route[1];
}

// Region upstream defaults.
const regionDefault = region => {
	const match = kdl.match(new RegExp(`^\\tregion-upstreams-${region} (.*)$`, "m"));
	return match ? strings(match[1]) : [];
};
const regions = { global: regionDefault("global"), us: regionDefault("us"), eu: regionDefault("eu") };

// Per-model registry axes: `models "<id>" … { … }` blocks carrying a rotation.
const axes = {};
for (const match of kdl.matchAll(/^\tmodels ((?:"[^"]+" )+)[^{\n]*\{/gm)) {
	const body = block(kdl, match.index + match[0].length - 1);
	if (!/upstream-rotation/.test(body)) continue;
	const line = name => body.match(new RegExp(`^\\t\\t${name}(.*)$`, "m"));
	const entry = {};
	const rotation = line("upstream-rotation");
	if (rotation) entry.rotation = strings(rotation[1]);
	for (const region of ["global", "us", "eu"]) {
		const override = line(`region-upstreams-${region}`);
		if (override) (entry.regionUpstreams ??= {})[region] = strings(override[1]);
	}
	const euLimits = body.match(/region-limits-eu \{([^}]*)\}/);
	if (euLimits) {
		const context = euLimits[1].match(/context-window (\d+)/);
		const max = euLimits[1].match(/max-tokens (\d+)/);
		entry.euLimits = { ...(context && { contextWindow: +context[1] }), ...(max && { maxTokens: +max[1] }) };
	}
	const efforts = line("thinking-efforts");
	if (efforts) entry.efforts = strings(efforts[1]);
	const level = line("thinking-default-level");
	if (level) entry.defaultLevel = strings(level[1])[0];
	if (/default-reasoning-off #true/.test(body)) entry.defaultReasoningOff = true;
	const kind = line("kind");
	if (kind) entry.kind = strings(kind[1])[0];
	const family = line("routing-family");
	if (family) entry.routingFamily = strings(family[1])[0];
	const entitlementStart = body.indexOf("entitlement {");
	if (entitlementStart >= 0) {
		const gates = block(body, body.indexOf("{", entitlementStart));
		const flag = gates.match(/feature-flag "([^"]+)"/);
		const deprecation = gates.match(/deprecation-flag "([^"]+)"/);
		const base = gates.match(/base-variant "([^"]+)"/);
		if (flag) entry.featureFlag = flag[1];
		if (deprecation) entry.deprecationFlag = deprecation[1];
		if (/requires-explicit-opt-in #true/.test(gates)) entry.requiresExplicitOptIn = true;
		if (base) entry.baseVariant = base[1];
	}
	for (const id of strings(match[1])) axes[id] = entry;
}

const models = seed.map(row => ({
	id: row.id,
	name: row.name,
	wire: wires[row.id] ?? "openai-completions",
	reasoning: row.reasoning === true,
	images: (row.input ?? []).includes("image"),
	contextWindow: row.contextWindow ?? null,
	maxTokens: row.maxTokens ?? null,
	...axes[row.id],
}));
const missing = models.filter(model => !model.rotation).map(model => model.id);
if (missing.length) throw new Error(`no registry axes for ${missing.join(", ")}`);

fs.writeFileSync(out, `${JSON.stringify({ regionUpstreams: regions, models }, null, "\t")}\n`);
console.log(`wrote ${models.length} Factory Droid models to ${path.relative(process.cwd(), out)}`);
