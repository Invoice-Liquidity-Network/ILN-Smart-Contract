/**
 * Tests for generate-sdk.ts (Issue #382 spike).
 *
 *   npx tsx --test scripts/generate-sdk.test.ts
 */
import { test } from "node:test";
import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import {
  generateMethodStub,
  generateSdkFiles,
  loadSpecFromCli,
  mapRustTypeToTs,
  normalizeSpec,
  snakeToCamel,
} from "./generate-sdk.ts";

test("mapRustTypeToTs maps Soroban scalars", () => {
  assert.equal(mapRustTypeToTs("u64"), "bigint");
  assert.equal(mapRustTypeToTs("Address"), "string");
  assert.equal(mapRustTypeToTs("Result<u64, ContractError>"), "bigint");
  assert.equal(mapRustTypeToTs("Option<BytesN<32>>"), "Buffer | undefined");
});

test("mapRustTypeToTs recurses into nested Soroban generics", () => {
  assert.equal(mapRustTypeToTs("Option<Vec<u64>>"), "bigint[] | undefined");
  assert.equal(mapRustTypeToTs("Vec<Vec<u64>>"), "bigint[][]");
  assert.equal(mapRustTypeToTs("Vec<Address>"), "string[]");
  assert.equal(mapRustTypeToTs("Result<Vec<u64>, ContractError>"), "bigint[]");
  assert.equal(mapRustTypeToTs("Option<Option<u64>>"), "bigint | undefined | undefined");
});

test("mapRustTypeToTs rejects unsupported generic shapes with a diagnostic", () => {
  assert.throws(() => mapRustTypeToTs("Map<u64, u64>"), /Unsupported|Map/);
});

test("normalizeSpec flattens nested stellar inspect generics", () => {
  const raw = [
    {
      name: "submit_invoice",
      inputs: [
        { name: "referral_code", type: { option: "BytesN<32>" } },
        { name: "allowed_lps", type: { option: { vec: "Address" } } },
      ],
      outputs: [{ type: { result: { ok: "u64", error: "ContractError" } } }],
    },
  ];
  const spec = normalizeSpec(raw, "synthetic-inspect");
  assert.equal(spec.functions.length, 1);
  const fn = spec.functions[0]!;
  assert.equal(fn.parameters.find((p) => p.name === "referral_code")?.type, "Option<BytesN<32>>");
  assert.equal(fn.parameters.find((p) => p.name === "allowed_lps")?.type, "Option<Vec<Address>>");
});

test("generateMethodStub emits nested generic return types for read-only fns", () => {
  const stub = generateMethodStub({
    name: "list_amounts",
    doc: "",
    parameters: [],
    returns: "Result<Vec<u64>, ContractError>",
    readOnly: true,
  });
  assert.match(stub, /Promise<bigint\[\]>/);
  assert.doesNotMatch(stub, /Promise<unknown>/);
});

test("snakeToCamel converts contract names", () => {
  assert.equal(snakeToCamel("get_invoice"), "getInvoice");
  assert.equal(snakeToCamel("mark_paid"), "markPaid");
});

test("normalizeSpec accepts stellar inspect JSON array", () => {
  const fixture = path.join(
    path.dirname(new URL(import.meta.url).pathname),
    "../docs/fixtures/stellar-inspect-invoice_liquidity.sample.json"
  );
  const raw = JSON.parse(fs.readFileSync(fixture, "utf8"));
  const spec = normalizeSpec(raw, fixture);
  assert.ok(spec.functions.length >= 4);
  const names = spec.functions.map((f) => f.name);
  assert.ok(names.includes("get_invoice"));
  assert.ok(names.includes("cancel_invoice"));
  assert.ok(names.includes("mark_paid"));
});

test("normalizeSpec accepts gen-spec contract-spec.json shape", () => {
  const specPath = path.join(
    path.dirname(new URL(import.meta.url).pathname),
    "../docs/contract-spec.json"
  );
  const raw = JSON.parse(fs.readFileSync(specPath, "utf8"));
  const spec = normalizeSpec(raw, specPath);
  assert.equal(spec.functions.length, raw.functionCount);
});

test("generateSdkFiles writes at least three typed stubs", () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "iln-sdk-gen-"));
  const spec = loadSpecFromCli({
    inspectJson: "docs/fixtures/stellar-inspect-invoice_liquidity.sample.json",
  });
  const { count, files } = generateSdkFiles(spec, tmp, [
    "get_invoice",
    "cancel_invoice",
    "mark_paid",
  ]);
  assert.equal(count, 3);
  assert.ok(files.some((f) => f.endsWith("getInvoice.generated.ts")));
  assert.ok(files.some((f) => f.endsWith("cancelInvoice.generated.ts")));
  assert.ok(files.some((f) => f.endsWith("markPaid.generated.ts")));

  const getInvoice = fs.readFileSync(path.join(tmp, "getInvoice.generated.ts"), "utf8");
  assert.match(getInvoice, /export async function getInvoice/);
  assert.match(getInvoice, /invoiceId: bigint/);
  assert.match(getInvoice, /Promise<unknown>/);
});
