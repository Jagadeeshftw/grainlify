/**
 * ProgramEscrowClient tests for the idempotent payout, split, claim and
 * batch-receipt methods. `SorobanRpc.Server` is mocked; no network calls.
 */
jest.mock("@stellar/stellar-sdk", () => {
  const actual = jest.requireActual("@stellar/stellar-sdk");
  return {
    ...actual,
    SorobanRpc: {
      ...actual.SorobanRpc,
      Server: jest.fn(),
      assembleTransaction: jest.fn(),
    },
  };
});

import {
  Account,
  Keypair,
  SorobanRpc,
  StrKey,
  nativeToScVal,
  scValToNative,
  xdr,
} from "@stellar/stellar-sdk";
import { ProgramEscrowClient } from "../program-escrow-client";
import { PROGRAM_ESCROW_SPEC } from "../contract-spec";
import {
  ContractError,
  ContractErrorCode,
  PROGRAM_ESCROW_ERROR_MAP,
  ValidationError,
  parseContractErrorByCode,
} from "../errors";

const CONTRACT_ID = StrKey.encodeContract(Buffer.alloc(32, 3));
const RECIPIENT_1 = Keypair.random().publicKey();
const RECIPIENT_2 = Keypair.random().publicKey();
const ADMIN = Keypair.random().publicKey();
const RPC_URL = "https://soroban-testnet.stellar.org";
const PASSPHRASE = "Test SDF Network ; September 2015";
const MERKLE_ROOT = Buffer.alloc(32, 7);

type MockServer = {
  getAccount: jest.Mock;
  simulateTransaction: jest.Mock;
  sendTransaction: jest.Mock;
  getTransaction: jest.Mock;
};

const ServerCtor = SorobanRpc.Server as unknown as jest.Mock;
const assembleTransaction =
  SorobanRpc.assembleTransaction as unknown as jest.Mock;

let server: MockServer;
let client: ProgramEscrowClient;
let keypair: Keypair;

function entry(key: string, value: xdr.ScVal): xdr.ScMapEntry {
  return new xdr.ScMapEntry({ key: xdr.ScVal.scvSymbol(key), val: value });
}

function struct(fields: Record<string, xdr.ScVal>): xdr.ScVal {
  return xdr.ScVal.scvMap(
    Object.entries(fields).map(([k, v]) => entry(k, v)),
  );
}

const s = (v: string) => nativeToScVal(v, { type: "string" });
const addr = (v: string) => nativeToScVal(v, { type: "address" });
const i128 = (v: bigint) => nativeToScVal(v, { type: "i128" });
const u64 = (v: bigint) => nativeToScVal(v, { type: "u64" });
const u32 = (v: number) => nativeToScVal(v, { type: "u32" });

function programDataRetval(): xdr.ScVal {
  return struct({
    program_id: s("prog-1"),
    total_funds: i128(50_000n),
    remaining_balance: i128(9_000n),
    authorized_payout_key: addr(RECIPIENT_1),
    payout_history: xdr.ScVal.scvVec([]),
    token_address: addr(RECIPIENT_2),
    risk_flags: u32(0),
    initial_liquidity: i128(50_000n),
  });
}

function simulateRead(retval: xdr.ScVal): void {
  server.simulateTransaction.mockResolvedValueOnce({ result: { retval } });
}

function simulateWrite(returnValue?: xdr.ScVal): void {
  server.simulateTransaction.mockResolvedValueOnce({
    result: { retval: returnValue ?? xdr.ScVal.scvVoid() },
  });
  server.getTransaction.mockResolvedValueOnce({
    status: SorobanRpc.Api.GetTransactionStatus.SUCCESS,
    returnValue,
  });
}

beforeEach(() => {
  keypair = Keypair.random();
  server = {
    getAccount: jest
      .fn()
      .mockResolvedValue(new Account(keypair.publicKey(), "1")),
    simulateTransaction: jest.fn(),
    sendTransaction: jest
      .fn()
      .mockResolvedValue({ status: "PENDING", hash: "hash-1" }),
    getTransaction: jest.fn(),
  };
  ServerCtor.mockImplementation(() => server);
  assembleTransaction.mockImplementation((transaction: any) => ({
    build: () => transaction,
  }));
  client = new ProgramEscrowClient({
    contractId: CONTRACT_ID,
    rpcUrl: RPC_URL,
    networkPassphrase: PASSPHRASE,
    sourceKeypair: keypair,
  });
});

afterEach(() => {
  jest.clearAllMocks();
});

// ---------------------------------------------------------------------------
// Spec encoding
// ---------------------------------------------------------------------------

describe("PROGRAM_ESCROW_SPEC new entrypoints", () => {
  it("declares the correct read-only flags", () => {
    const readOnly = [
      "get_idempotency_key_status",
      "get_split_config",
      "preview_split",
      "get_claim",
      "get_claim_window",
      "get_batch_receipt",
    ];
    const writable = [
      "single_payout_idempotent",
      "batch_payout_idempotent",
      "set_split_config",
      "disable_split_config",
      "execute_split_payout",
      "create_pending_claim",
      "execute_claim",
      "cancel_claim",
      "batch_payout_with_receipt",
    ];
    for (const m of readOnly) {
      expect(PROGRAM_ESCROW_SPEC.hasMethod(m)).toBe(true);
      expect(PROGRAM_ESCROW_SPEC.isReadOnly(m)).toBe(true);
    }
    for (const m of writable) {
      expect(PROGRAM_ESCROW_SPEC.hasMethod(m)).toBe(true);
      expect(PROGRAM_ESCROW_SPEC.isReadOnly(m)).toBe(false);
    }
  });

  it("encodes single_payout_idempotent (Some and None key)", () => {
    const withKey = PROGRAM_ESCROW_SPEC.encodeArgs(
      "single_payout_idempotent",
      { recipient: RECIPIENT_1, amount: 500n, idempotency_key: "key-1" },
    );
    expect(withKey).toHaveLength(3);
    expect(scValToNative(withKey[0])).toBe(RECIPIENT_1);
    expect(scValToNative(withKey[1])).toBe(500n);
    expect(scValToNative(withKey[2])).toBe("key-1");

    const withoutKey = PROGRAM_ESCROW_SPEC.encodeArgs(
      "single_payout_idempotent",
      { recipient: RECIPIENT_1, amount: 500n, idempotency_key: null },
    );
    expect(withoutKey[2].switch()).toBe(xdr.ScValType.scvVoid());
  });

  it("encodes batch_payout_idempotent", () => {
    const encoded = PROGRAM_ESCROW_SPEC.encodeArgs(
      "batch_payout_idempotent",
      {
        idempotency_key: "batch-1",
        recipients: [RECIPIENT_1, RECIPIENT_2],
        amounts: [100n, 200n],
      },
    );
    expect(encoded).toHaveLength(3);
    expect(scValToNative(encoded[0])).toBe("batch-1");
    expect(scValToNative(encoded[1])).toEqual([RECIPIENT_1, RECIPIENT_2]);
    expect(scValToNative(encoded[2])).toEqual([100n, 200n]);
  });

  it("encodes get_idempotency_key_status and get_batch_receipt", () => {
    const status = PROGRAM_ESCROW_SPEC.encodeArgs(
      "get_idempotency_key_status",
      { idempotency_key: "key-1" },
    );
    expect(scValToNative(status[0])).toBe("key-1");

    const receipt = PROGRAM_ESCROW_SPEC.encodeArgs("get_batch_receipt", {
      receipt_id: 7,
    });
    expect(scValToNative(receipt[0])).toBe(7n);
  });

  it("encodes split configuration entrypoints and struct types", () => {
    const encoded = PROGRAM_ESCROW_SPEC.encodeArgs("set_split_config", {
      program_id: "prog-1",
      beneficiaries: [
        { recipient: RECIPIENT_1, share_bps: 7_000n },
        { recipient: RECIPIENT_2, share_bps: 3_000n },
      ],
    });
    expect(encoded).toHaveLength(2);
    const native = scValToNative(encoded[1]);
    expect(native).toHaveLength(2);
    expect(native[0].recipient).toBe(RECIPIENT_1);
    expect(native[0].share_bps).toBe(7_000n);

    const exec = PROGRAM_ESCROW_SPEC.encodeArgs("execute_split_payout", {
      program_id: "prog-1",
      total_amount: 1_000n,
    });
    expect(scValToNative(exec[0])).toBe("prog-1");
    expect(scValToNative(exec[1])).toBe(1_000n);

    const preview = PROGRAM_ESCROW_SPEC.encodeArgs("preview_split", {
      program_id: "prog-1",
      total_amount: 1_000n,
    });
    expect(preview).toHaveLength(2);
  });

  it("encodes claim entrypoints", () => {
    const create = PROGRAM_ESCROW_SPEC.encodeArgs("create_pending_claim", {
      program_id: "prog-1",
      recipient: RECIPIENT_1,
      amount: 250n,
      claim_deadline: 1_800_000_000,
    });
    expect(create).toHaveLength(4);
    expect(scValToNative(create[3])).toBe(1_800_000_000n);

    const execute = PROGRAM_ESCROW_SPEC.encodeArgs("execute_claim", {
      program_id: "prog-1",
      claim_id: 3,
      recipient: RECIPIENT_1,
    });
    expect(scValToNative(execute[1])).toBe(3n);

    const cancel = PROGRAM_ESCROW_SPEC.encodeArgs("cancel_claim", {
      program_id: "prog-1",
      claim_id: 3,
      admin: ADMIN,
    });
    expect(scValToNative(cancel[2])).toBe(ADMIN);

    const get = PROGRAM_ESCROW_SPEC.encodeArgs("get_claim", {
      program_id: "prog-1",
      claim_id: 3,
    });
    expect(scValToNative(get[1])).toBe(3n);

    expect(PROGRAM_ESCROW_SPEC.encodeArgs("get_claim_window", {})).toEqual([]);
  });

  it("encodes batch_payout_with_receipt with BytesN<32> merkle root", () => {
    const encoded = PROGRAM_ESCROW_SPEC.encodeArgs(
      "batch_payout_with_receipt",
      {
        recipients: [RECIPIENT_1],
        amounts: [100n],
        merkle_root: MERKLE_ROOT,
      },
    );
    expect(encoded).toHaveLength(3);
    expect(Buffer.from(scValToNative(encoded[2]))).toEqual(MERKLE_ROOT);

    expect(() =>
      PROGRAM_ESCROW_SPEC.encodeArgs("batch_payout_with_receipt", {
        recipients: [RECIPIENT_1],
        amounts: [100n],
        merkle_root: Buffer.alloc(31),
      }),
    ).toThrow(ValidationError);
  });
});

// ---------------------------------------------------------------------------
// Client behaviour: writes, reads and parsing
// ---------------------------------------------------------------------------

describe("ProgramEscrowClient idempotent and split methods", () => {
  it("singlePayoutIdempotent encodes args, submits and parses ProgramData", async () => {
    simulateWrite(programDataRetval());
    const invokeSpy = jest.spyOn(client as any, "invokeContract");

    const result = await client.singlePayoutIdempotent(
      RECIPIENT_1,
      1_000n,
      "payout-key-1",
      keypair,
    );

    expect(invokeSpy).toHaveBeenCalledWith(
      "single_payout_idempotent",
      {
        recipient: RECIPIENT_1,
        amount: 1_000n,
        idempotency_key: "payout-key-1",
      },
      keypair,
    );
    expect(server.sendTransaction).toHaveBeenCalledTimes(1);
    expect(result.program_id).toBe("prog-1");
    expect(result.remaining_balance).toBe(9_000n);
  });

  it("singlePayoutIdempotent sends None when key is omitted", async () => {
    simulateWrite(programDataRetval());
    const invokeSpy = jest.spyOn(client as any, "invokeContract");

    await client.singlePayoutIdempotent(RECIPIENT_1, 1_000n, undefined, keypair);

    expect((invokeSpy.mock.calls[0][1] as any).idempotency_key).toBeNull();
  });

  it("batchPayoutIdempotent encodes args, submits and parses ProgramData", async () => {
    simulateWrite(programDataRetval());
    const invokeSpy = jest.spyOn(client as any, "invokeContract");

    const result = await client.batchPayoutIdempotent(
      "batch-key-1",
      [RECIPIENT_1, RECIPIENT_2],
      [100n, 200n],
      keypair,
    );

    expect(invokeSpy).toHaveBeenCalledWith(
      "batch_payout_idempotent",
      {
        idempotency_key: "batch-key-1",
        recipients: [RECIPIENT_1, RECIPIENT_2],
        amounts: [100n, 200n],
      },
      keypair,
    );
    expect(result.total_funds).toBe(50_000n);
  });

  it("getIdempotencyKeyStatus simulates and parses Some / None", async () => {
    const record = {
      idempotency_key: s("batch-key-1"),
      operation_type: xdr.ScVal.scvSymbol("singlepay"),
      success: xdr.ScVal.scvBool(true),
      executed_at: u64(1_700_000_000n),
      executor: addr(ADMIN),
      program_id: s("prog-1"),
      total_amount: i128(500n),
      recipient_count: u32(1),
      error_code: xdr.ScVal.scvVoid(),
    };
    simulateRead(struct(record));

    const parsed = await client.getIdempotencyKeyStatus("batch-key-1");
    expect(parsed?.idempotency_key).toBe("batch-key-1");
    expect(parsed?.success).toBe(true);
    expect(parsed?.total_amount).toBe(500n);
    expect(parsed?.error_code).toBeNull();
    expect(server.sendTransaction).not.toHaveBeenCalled();

    simulateRead(xdr.ScVal.scvVoid());
    await expect(client.getIdempotencyKeyStatus("unused")).resolves.toBeNull();
  });

  it("setSplitConfig and getSplitConfig encode and parse SplitConfig", async () => {
    const beneficiaries = [
      { recipient: RECIPIENT_1, share_bps: 7_000n },
      { recipient: RECIPIENT_2, share_bps: 3_000n },
    ];
    const configVal = struct({
      program_id: s("prog-1"),
      beneficiaries: xdr.ScVal.scvVec([
        struct({ recipient: addr(RECIPIENT_1), share_bps: i128(7_000n) }),
        struct({ recipient: addr(RECIPIENT_2), share_bps: i128(3_000n) }),
      ]),
      active: xdr.ScVal.scvBool(true),
    });

    simulateWrite(configVal);
    const saved = await client.setSplitConfig("prog-1", beneficiaries, keypair);
    expect(saved.program_id).toBe("prog-1");
    expect(saved.active).toBe(true);
    expect(saved.beneficiaries[0].recipient).toBe(RECIPIENT_1);

    simulateRead(configVal);
    const fetched = await client.getSplitConfig("prog-1");
    expect(fetched?.beneficiaries[1].share_bps).toBe(3_000n);

    simulateRead(xdr.ScVal.scvVoid());
    await expect(client.getSplitConfig("none")).resolves.toBeNull();
  });

  it("setSplitConfig rejects invalid shares client-side", async () => {
    await expect(
      client.setSplitConfig(
        "prog-1",
        [{ recipient: RECIPIENT_1, share_bps: 9_999n }],
        keypair,
      ),
    ).rejects.toThrow(ValidationError);
    expect(server.simulateTransaction).not.toHaveBeenCalled();
  });

  it("disableSplitConfig submits without returning a value", async () => {
    simulateWrite();
    const invokeSpy = jest.spyOn(client as any, "invokeContract");

    await expect(
      client.disableSplitConfig("prog-1", keypair),
    ).resolves.toBeUndefined();
    expect(invokeSpy).toHaveBeenCalledWith(
      "disable_split_config",
      { program_id: "prog-1" },
      keypair,
    );
  });

  it("executeSplitPayout parses SplitPayoutResult and previewSplit parses splits", async () => {
    simulateWrite(
      struct({
        total_distributed: i128(1_000n),
        recipient_count: u32(2),
        remaining_balance: i128(4_000n),
      }),
    );
    const result = await client.executeSplitPayout("prog-1", 1_000n, keypair);
    expect(result.total_distributed).toBe(1_000n);
    expect(result.recipient_count).toBe(2);
    expect(result.remaining_balance).toBe(4_000n);
    server.sendTransaction.mockClear();

    simulateRead(
      xdr.ScVal.scvVec([
        struct({ recipient: addr(RECIPIENT_1), share_bps: i128(700n) }),
        struct({ recipient: addr(RECIPIENT_2), share_bps: i128(300n) }),
      ]),
    );
    const preview = await client.previewSplit("prog-1", 1_000n);
    expect(preview).toEqual([
      { recipient: RECIPIENT_1, share_bps: 700n },
      { recipient: RECIPIENT_2, share_bps: 300n },
    ]);
    expect(server.sendTransaction).not.toHaveBeenCalled();
  });
});

describe("ProgramEscrowClient claims and batch receipts", () => {
  const claimVal = () =>
    struct({
      claim_id: u64(5n),
      program_id: s("prog-1"),
      recipient: addr(RECIPIENT_1),
      amount: i128(600n),
      claim_deadline: u64(1_800_000_000n),
      created_at: u64(1_700_000_000n),
      status: xdr.ScVal.scvVec([xdr.ScVal.scvSymbol("Pending")]),
    });

  it("createPendingClaim encodes and returns the claim id", async () => {
    simulateWrite(u64(5n));
    const invokeSpy = jest.spyOn(client as any, "invokeContract");

    const id = await client.createPendingClaim(
      "prog-1",
      RECIPIENT_1,
      600n,
      1_800_000_000,
      keypair,
    );

    expect(id).toBe(5n);
    expect(invokeSpy).toHaveBeenCalledWith(
      "create_pending_claim",
      {
        program_id: "prog-1",
        recipient: RECIPIENT_1,
        amount: 600n,
        claim_deadline: 1_800_000_000,
      },
      keypair,
    );
  });

  it("executeClaim and cancelClaim submit with expected args", async () => {
    simulateWrite();
    const invokeSpy = jest.spyOn(client as any, "invokeContract");

    await expect(
      client.executeClaim("prog-1", 5, RECIPIENT_1, keypair),
    ).resolves.toBeUndefined();
    expect(invokeSpy).toHaveBeenCalledWith(
      "execute_claim",
      { program_id: "prog-1", claim_id: 5, recipient: RECIPIENT_1 },
      keypair,
    );

    simulateWrite();
    await expect(
      client.cancelClaim("prog-1", 5n, ADMIN, keypair),
    ).resolves.toBeUndefined();
    expect(invokeSpy).toHaveBeenCalledWith(
      "cancel_claim",
      { program_id: "prog-1", claim_id: 5n, admin: ADMIN },
      keypair,
    );
  });

  it("getClaim parses ClaimRecord with enum status; getClaimWindow returns u64", async () => {
    simulateRead(claimVal());
    const claim = await client.getClaim("prog-1", 5);
    expect(claim.claim_id).toBe(5n);
    expect(claim.amount).toBe(600n);
    expect(claim.status).toBe("Pending");
    expect(server.sendTransaction).not.toHaveBeenCalled();

    simulateRead(u64(86_400n));
    await expect(client.getClaimWindow()).resolves.toBe(86_400n);
  });

  it("batchPayoutWithReceipt parses BatchReceipt", async () => {
    const receiptVal = struct({
      version: u32(1),
      batch_id: u64(0n),
      merkle_root: nativeToScVal(MERKLE_ROOT, { type: "bytes" }),
      total_amount: i128(300n),
      recipient_count: u32(2),
      timestamp: u64(1_700_000_000n),
    });
    simulateWrite(receiptVal);
    const invokeSpy = jest.spyOn(client as any, "invokeContract");

    const receipt = await client.batchPayoutWithReceipt(
      [RECIPIENT_1, RECIPIENT_2],
      [100n, 200n],
      MERKLE_ROOT,
      keypair,
    );

    expect(invokeSpy).toHaveBeenCalledWith(
      "batch_payout_with_receipt",
      {
        recipients: [RECIPIENT_1, RECIPIENT_2],
        amounts: [100n, 200n],
        merkle_root: MERKLE_ROOT,
      },
      keypair,
    );
    expect(receipt.version).toBe(1);
    expect(receipt.total_amount).toBe(300n);
    expect(receipt.recipient_count).toBe(2);
    expect(Buffer.from(receipt.merkle_root)).toEqual(MERKLE_ROOT);
  });

  it("getBatchReceipt parses Some / None", async () => {
    simulateRead(
      struct({
        version: u32(1),
        batch_id: u64(3n),
        merkle_root: nativeToScVal(MERKLE_ROOT, { type: "bytes" }),
        total_amount: i128(300n),
        recipient_count: u32(2),
        timestamp: u64(1_700_000_000n),
      }),
    );
    const receipt = await client.getBatchReceipt(3);
    expect(receipt?.batch_id).toBe(3n);

    simulateRead(xdr.ScVal.scvVoid());
    await expect(client.getBatchReceipt(99)).resolves.toBeNull();
  });
});

// ---------------------------------------------------------------------------
// Idempotency key validation & error mapping
// ---------------------------------------------------------------------------

describe("idempotency key validation and error mapping", () => {
  const invalidKeys = ["", "bad key", "bad/key", "café", "a".repeat(129), "!"];

  it.each(invalidKeys)(
    "rejects invalid key %p before any RPC call",
    async (key) => {
      await expect(
        client.singlePayoutIdempotent(RECIPIENT_1, 100n, key, keypair),
      ).rejects.toMatchObject({
        code: ContractErrorCode.IDEMPOTENCY_KEY_INVALID,
      });
      await expect(
        client.batchPayoutIdempotent(key, [RECIPIENT_1], [100n], keypair),
      ).rejects.toThrow(ContractError);
      expect(server.simulateTransaction).not.toHaveBeenCalled();
      expect(server.sendTransaction).not.toHaveBeenCalled();
    },
  );

  it("accepts boundary-length keys (1 and 128 chars)", async () => {
    for (const key of ["a", "A".repeat(128), "abc_DEF-123"]) {
      simulateWrite(programDataRetval());
      await expect(
        client.batchPayoutIdempotent(key, [RECIPIENT_1], [100n], keypair),
      ).resolves.toBeDefined();
    }
  });

  it("rejects mismatched batch arrays and non-positive amounts", async () => {
    await expect(
      client.batchPayoutIdempotent("key-1", [RECIPIENT_1], [], keypair),
    ).rejects.toThrow(ValidationError);
    await expect(
      client.batchPayoutIdempotent("key-1", [RECIPIENT_1], [0n], keypair),
    ).rejects.toThrow(ValidationError);
  });

  it("maps program-escrow numeric errors including idempotency and split codes", () => {
    expect(parseContractErrorByCode(21, "program_escrow").code).toBe(
      ContractErrorCode.IDEMPOTENCY_KEY_INVALID,
    );
    expect(parseContractErrorByCode(416, "program_escrow").code).toBe(
      ContractErrorCode.IDEMPOTENCY_KEY_INVALID,
    );
    expect(parseContractErrorByCode(305, "program_escrow").code).toBe(
      ContractErrorCode.SPLIT_CONFIG_NOT_SET,
    );
    expect(parseContractErrorByCode(500, "program_escrow").code).toBe(
      ContractErrorCode.CLAIM_NOT_FOUND,
    );
    expect(parseContractErrorByCode(414, "program_escrow").code).toBe(
      ContractErrorCode.BATCH_RECEIPT_NOT_FOUND,
    );
    expect(PROGRAM_ESCROW_ERROR_MAP[21]).toBe(
      ContractErrorCode.IDEMPOTENCY_KEY_INVALID,
    );
  });

  it("surfaces host contract errors through the program_escrow map", async () => {
    server.simulateTransaction.mockRejectedValueOnce(
      new Error("HostError: Error(Contract, 21)"),
    );
    await expect(
      client.getClaimWindow(),
    ).rejects.toMatchObject({
      code: ContractErrorCode.IDEMPOTENCY_KEY_INVALID,
      contractErrorCode: 21,
    });

    server.simulateTransaction.mockRejectedValueOnce(
      new Error("HostError: Error(Contract, 502)"),
    );
    await expect(client.getClaim("prog-1", 1)).rejects.toMatchObject({
      code: ContractErrorCode.CLAIM_EXPIRED,
      contractErrorCode: 502,
    });
  });
});
