import * as fs from "fs";
import * as path from "path";
import {
  BOUNTY_ESCROW_SPEC,
  ContractSpecDefinition,
  SpecTypeDefinition,
} from "../contract-spec";
import bountyEscrowSpecJson from "../specs/bounty-escrow-spec.json";

const RUST_SOURCE_PATH = path.resolve(
  __dirname,
  "../../../bounty_escrow/contracts/escrow/src/lib.rs",
);
const rustSource = fs.readFileSync(RUST_SOURCE_PATH, "utf8");
const definition = bountyEscrowSpecJson as ContractSpecDefinition;

function splitTopLevel(input: string): string[] {
  const parts: string[] = [];
  let depthAngle = 0;
  let depthParen = 0;
  let start = 0;
  for (let i = 0; i < input.length; i++) {
    const ch = input[i];
    if (ch === "<") depthAngle++;
    else if (ch === ">") depthAngle--;
    else if (ch === "(") depthParen++;
    else if (ch === ")") depthParen--;
    else if (ch === "," && depthAngle === 0 && depthParen === 0) {
      parts.push(input.slice(start, i).trim());
      start = i + 1;
    }
  }
  const tail = input.slice(start).trim();
  if (tail.length > 0) parts.push(tail);
  return parts;
}

function rustFnParams(source: string, name: string): string[] | null {
  const re = new RegExp(
    `^\\s*pub\\s+fn\\s+${name}\\s*\\(([\\s\\S]*?)\\)\\s*(?:->|\\{)`,
    "m",
  );
  const match = source.match(re);
  if (!match) return null;
  return splitTopLevel(match[1])
    .map((part) => part.split(":")[0].trim())
    .filter((param) => param.length > 0 && param !== "env");
}

function rustStructFields(
  source: string,
  name: string,
): Array<{ name: string; type: string }> | null {
  const re = new RegExp(
    `^\\s*pub\\s+struct\\s+${name}\\s*\\{([\\s\\S]*?)^\\s*\\}`,
    "m",
  );
  const match = source.match(re);
  if (!match) return null;
  const fields: Array<{ name: string; type: string }> = [];
  for (const rawLine of match[1].split(/\r?\n/)) {
    const line = rawLine.replace(/\/\/.*$/, "").trim();
    const fieldMatch = line.match(/^pub\s+(\w+)\s*:\s*([^,]+),?$/);
    if (fieldMatch) {
      fields.push({
        name: fieldMatch[1],
        type: fieldMatch[2].replace(/\s+/g, "").replace(/soroban_sdk::/g, ""),
      });
    }
  }
  return fields;
}

function rustEnumVariants(source: string, name: string): string[] | null {
  const re = new RegExp(
    `^\\s*pub\\s+enum\\s+${name}\\s*\\{([\\s\\S]*?)^\\s*\\}`,
    "m",
  );
  const match = source.match(re);
  if (!match) return null;
  const variants: string[] = [];
  for (const rawLine of match[1].split(/\r?\n/)) {
    const line = rawLine.replace(/\/\/.*$/, "").trim();
    const variantMatch = line.match(/^(\w+)\s*(?:=\s*\d+)?\s*,?$/);
    if (variantMatch) variants.push(variantMatch[1]);
  }
  return variants;
}

function checkSpecAgainstRust(
  source: string,
  spec: ContractSpecDefinition,
): void {
  for (const ep of spec.entrypoints) {
    const actualParams = rustFnParams(source, ep.name);
    if (!actualParams) {
      throw new Error(`Rust entrypoint "${ep.name}" not found in lib.rs`);
    }
    const expectedParams = ep.parameters.map((p) => p.name);
    if (
      actualParams.length !== expectedParams.length ||
      actualParams.some((p, i) => p !== expectedParams[i])
    ) {
      throw new Error(
        `Parameter drift for "${ep.name}": spec has [${expectedParams.join(", ")}], Rust has [${actualParams.join(", ")}]`,
      );
    }
  }

  for (const [typeName, typeDef] of Object.entries(spec.types ?? {})) {
    checkTypeAgainstRust(source, typeName, typeDef);
  }
}

function checkTypeAgainstRust(
  source: string,
  typeName: string,
  typeDef: SpecTypeDefinition,
): void {
  if (typeDef.kind === "struct") {
    const actualFields = rustStructFields(source, typeName);
    if (!actualFields) {
      throw new Error(`Rust struct "${typeName}" not found in lib.rs`);
    }
    const expected = typeDef.fields.map((f) => ({ name: f.name, type: f.type }));
    if (
      actualFields.length !== expected.length ||
      actualFields.some(
        (f, i) => f.name !== expected[i].name || f.type !== expected[i].type,
      )
    ) {
      throw new Error(
        `Field drift for struct "${typeName}": spec has [${expected
          .map((f) => `${f.name}:${f.type}`)
          .join(", ")}], Rust has [${actualFields
          .map((f) => `${f.name}:${f.type}`)
          .join(", ")}]`,
      );
    }
  } else if (typeDef.kind === "enum") {
    const actualVariants = rustEnumVariants(source, typeName);
    if (!actualVariants) {
      throw new Error(`Rust enum "${typeName}" not found in lib.rs`);
    }
    const expected = typeDef.variants.map((v) => v.name);
    if (
      actualVariants.length !== expected.length ||
      actualVariants.some((v, i) => v !== expected[i])
    ) {
      throw new Error(
        `Variant drift for enum "${typeName}": spec has [${expected.join(", ")}], Rust has [${actualVariants.join(", ")}]`,
      );
    }
  }
}

describe("BountyEscrowClient spec drift against Rust contract", () => {
  it("covers every entrypoint the client calls", () => {
    expect(BOUNTY_ESCROW_SPEC.getMethodNames().sort()).toEqual(
      [
        "init",
        "lock_funds",
        "batch_lock_funds",
        "release_funds",
        "partial_release",
        "refund",
        "approve_refund",
        "get_escrow_info",
        "get_balance",
        "get_refund_eligibility",
        "set_paused",
        "get_pause_flags",
      ].sort(),
    );
  });

  it("matches Rust entrypoint parameters, struct fields and enum variants", () => {
    expect(() => checkSpecAgainstRust(rustSource, definition)).not.toThrow();
  });

  it("catches a renamed LockFundsItem field in the spec", () => {
    const renamed: ContractSpecDefinition = {
      ...definition,
      types: {
        ...definition.types,
        LockFundsItem: {
          kind: "struct",
          fields: definition.types!.LockFundsItem.kind === "struct"
            ? definition.types!.LockFundsItem.fields.map((f) =>
                f.name === "bounty_id" ? { ...f, name: "id" } : f,
              )
            : [],
        },
      },
    };
    expect(() => checkSpecAgainstRust(rustSource, renamed)).toThrow(
      /LockFundsItem/,
    );
  });

  it("catches a renamed field in the Rust source", () => {
    const mutatedSource = rustSource.replace(
      /(pub struct LockFundsItem \{[\s\S]*?pub )bounty_id(:)/,
      "$1id$2",
    );
    expect(mutatedSource).not.toBe(rustSource);
    expect(() => checkSpecAgainstRust(mutatedSource, definition)).toThrow(
      /LockFundsItem/,
    );
  });
});
