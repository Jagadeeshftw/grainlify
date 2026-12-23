import {
  BASE_FEE,
  Contract,
  Keypair,
  SorobanRpc,
  TransactionBuilder,
  scValToNative,
  xdr,
} from "@stellar/stellar-sdk";
import {
  ContractSpec,
  PROGRAM_ESCROW_SPEC,
  SEP41_TOKEN_SPEC,
} from "./contract-spec";
import {
  ContractErrorCode,
  NetworkError,
  ValidationError,
  createContractError,
} from "./errors";
import { BaseClientConfig, BaseContractClient } from "./base-client";

export interface ProgramEscrowConfig extends BaseClientConfig {
  /** Optional custom contract spec. Defaults to `PROGRAM_ESCROW_SPEC`. */
  spec?: ContractSpec;
}

export interface ProgramData {
  program_id: string;
  total_funds: bigint;
  remaining_balance: bigint;
  authorized_payout_key: string;
  payout_history: PayoutRecord[];
  token_address: string;
  risk_flags: number;
  /** Initial liquidity provided by the program creator. */
  initial_liquidity: bigint;
}

export interface PayoutRecord {
  recipient: string;
  amount: bigint;
  timestamp: number;
}

export interface ProgramReleaseSchedule {
  schedule_id: bigint;
  recipient: string;
  amount: bigint;
  release_timestamp: number;
  released: boolean;
  /** Timestamp when the schedule was released (undefined if not yet released). */
  released_at?: number;
  /** Address that triggered the release (undefined if not yet released). */
  released_by?: string;
}

/**
 * Filter options for querying payout history.
 * Maps to the Soroban contract's `PayoutQueryFilter` struct.
 */
export interface PayoutQueryFilter {
  recipient?: string;
  min_amount?: bigint;
  max_amount?: bigint;
  min_timestamp?: number;
  max_timestamp?: number;
}

/**
 * Filter options for querying release schedules.
 * Maps to the Soroban contract's `ScheduleQueryFilter` struct.
 */
export interface ScheduleQueryFilter {
  recipient?: string;
  released?: boolean;
  min_amount?: bigint;
  max_amount?: bigint;
  min_release_timestamp?: number;
  max_release_timestamp?: number;
}

export interface IdempotencyRecord {
  idempotency_key: string;
  operation_type: string;
  success: boolean;
  executed_at: bigint;
  executor: string;
  program_id: string;
  total_amount: bigint;
  recipient_count: number;
  error_code: number | null;
}

export interface BeneficiarySplit {
  recipient: string;
  share_bps: bigint;
}

export interface SplitConfig {
  program_id: string;
  beneficiaries: BeneficiarySplit[];
  active: boolean;
}

export interface SplitPayoutResult {
  total_distributed: bigint;
  recipient_count: number;
  remaining_balance: bigint;
}

export type ClaimStatus = "Pending" | "Completed" | "Cancelled" | "Expired";

export interface ClaimRecord {
  claim_id: bigint;
  program_id: string;
  recipient: string;
  amount: bigint;
  claim_deadline: bigint;
  created_at: bigint;
  status: ClaimStatus;
}

export interface BatchReceipt {
  version: number;
  batch_id: bigint;
  merkle_root: Uint8Array;
  total_amount: bigint;
  recipient_count: number;
  timestamp: bigint;
}

/**
 * Fetches all pages from a paginated contract query by repeatedly calling
 * `fetcher(offset, limit)` until a page shorter than `pageSize` is returned,
 * signalling the last (or only) page.
 *
 * NOTE: Designed for the contract's offset/limit pagination model. If the
 * contract ever adopts cursor-based pagination, update `fetcher` to accept a
 * cursor instead of an offset.
 *
 * Pages are fetched **sequentially** — each awaited before the next — so
 * results are accumulated in order and the RPC endpoint is not flooded.
 *
 * @param fetcher  Async function that accepts (offset, limit) and returns one page.
 * @param pageSize Items per page. Defaults to 50.
 * @returns All items across all pages, concatenated in order.
 */
export async function fetchAllPages<T>(
  fetcher: (offset: number, limit: number) => Promise<T[]>,
  pageSize: number = 50,
): Promise<T[]> {
  const all: T[] = [];
  let offset = 0;
  while (true) {
    const page = await fetcher(offset, pageSize);
    all.push(...page);
    if (page.length < pageSize) {
      break; // partial or empty page — we have reached the end
    }
    offset += pageSize;
  }
  return all;
}

/**
 * Client for interacting with the ProgramEscrow Soroban contract.
 *
 * Arguments are encoded from the contract spec (`PROGRAM_ESCROW_SPEC` by
 * default), and read-only entrypoints are derived from the same spec.
 */
export class ProgramEscrowClient extends BaseContractClient {
  private spec: ContractSpec;

  constructor(config: ProgramEscrowConfig) {
    super(config);
    this.spec = config.spec ?? PROGRAM_ESCROW_SPEC;
  }

  protected get contractErrorScope(): string {
    return "program_escrow";
  }

  protected isReadOnlyMethod(method: string): boolean {
    return this.spec.isReadOnly(method);
  }

  /**
   * Returns the `ContractSpec` used by this client for argument encoding
   * and read-only method detection.
   */
  getSpec(): ContractSpec {
    return this.spec;
  }

  /**
   * Generic spec-driven contract invocation.
   *
   * Encodes `namedArgs` using the contract spec. Read-only entrypoints
   * (as declared in the spec) are simulated and their decoded return value
   * is returned without submitting a transaction. State-changing entrypoints
   * are simulated, assembled, signed with `sourceKeypair` (or
   * `config.sourceKeypair`), submitted, and polled until finalized.
   *
   * Throws `ValidationError` listing allowed names if `method` is unknown
   * or if `namedArgs` contains unknown or missing required argument names.
   */
  async invoke<T = any>(
    method: string,
    namedArgs: Record<string, unknown> = {},
    sourceKeypair?: Keypair,
  ): Promise<T> {
    try {
      const result = await this.invokeContract(
        method,
        namedArgs,
        sourceKeypair,
      );
      return result as T;
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /**
   * Generic spec-driven simulation (read-only dry run).
   *
   * Encodes `namedArgs` using the contract spec and simulates the call
   * without signing or submitting a transaction, even for state-changing
   * entrypoints.
   *
   * Throws `ValidationError` listing allowed names if `method` is unknown
   * or if `namedArgs` contains unknown or missing required argument names.
   */
  async simulate<T = any>(
    method: string,
    namedArgs: Record<string, unknown> = {},
    sourceKeypair?: Keypair,
  ): Promise<T> {
    try {
      const result = await this.invokeContract(
        method,
        namedArgs,
        sourceKeypair,
        this.contract,
        this.spec,
        true,
      );
      return result as T;
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /**
   * Initialize a new program escrow
   */
  async initProgram(
    programId: string,
    authorizedPayoutKey: string,
    tokenAddress: string,
    sourceKeypair: Keypair,
    initialLiquidity: bigint = 0n,
  ): Promise<ProgramData> {
    if (!programId || programId.trim().length === 0) {
      throw new ValidationError("Program ID cannot be empty", "programId");
    }

    this.validateAddress(authorizedPayoutKey, "authorizedPayoutKey");
    this.validateContractAddress(tokenAddress, "tokenAddress");

    try {
      const result = await this.invokeContract(
        "init_program",
        {
          program_id: programId,
          authorized_payout_key: authorizedPayoutKey,
          token_address: tokenAddress,
          creator: sourceKeypair.publicKey(),
          initial_liquidity: initialLiquidity > 0n ? initialLiquidity : null,
          reference_hash: null,
        },
        sourceKeypair,
      );
      return this.parseProgramData(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /**
   * Lock funds into the program escrow
   */
  async lockProgramFunds(
    amount: bigint,
    sourceKeypair: Keypair,
  ): Promise<ProgramData> {
    if (amount <= 0n) {
      throw new ValidationError("Amount must be greater than zero", "amount");
    }

    try {
      const result = await this.invokeContract(
        "lock_program_funds",
        { amount },
        sourceKeypair,
      );
      return this.parseProgramData(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /** Publish a newly initialized program so payouts and releases are enabled. */
  async publishProgram(
    programId: string,
    caller: string,
    sourceKeypair: Keypair,
  ): Promise<ProgramData> {
    this.validateAddress(caller, "caller");
    try {
      const result = await this.invokeContract(
        "publish_program",
        { program_id: programId, caller },
        sourceKeypair,
      );
      return this.parseProgramData(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /** Transfer tokens to the escrow before calling lockProgramFunds. */
  async fundContract(amount: bigint, sourceKeypair: Keypair): Promise<void> {
    if (amount <= 0n) {
      throw new ValidationError("Amount must be greater than zero", "amount");
    }
    const program = await this.getProgramInfo();
    try {
      await this.invokeContract(
        "transfer",
        {
          from: sourceKeypair.publicKey(),
          to: this.config.contractId,
          amount,
        },
        sourceKeypair,
        new Contract(program.token_address),
        SEP41_TOKEN_SPEC,
      );
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /**
   * Execute batch payouts to multiple recipients
   */
  async batchPayout(
    recipients: string[],
    amounts: bigint[],
    sourceKeypair: Keypair,
  ): Promise<ProgramData> {
    this.validateBatchPayoutInputs(recipients, amounts);

    try {
      const result = await this.invokeContract(
        "batch_payout",
        { recipients, amounts },
        sourceKeypair,
      );
      return this.parseProgramData(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /**
   * Execute a single payout
   */
  async singlePayout(
    recipient: string,
    amount: bigint,
    sourceKeypair: Keypair,
  ): Promise<ProgramData> {
    this.validateAddress(recipient, "recipient");

    if (amount <= 0n) {
      throw new ValidationError("Amount must be greater than zero", "amount");
    }

    try {
      const result = await this.invokeContract(
        "single_payout",
        { recipient, amount },
        sourceKeypair,
      );
      return this.parseProgramData(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /**
   * Get program information
   */
  async getProgramInfo(): Promise<ProgramData> {
    try {
      const result = await this.invokeContract("get_program_info", {});
      return this.parseProgramData(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /**
   * Get remaining balance
   */
  async getRemainingBalance(): Promise<bigint> {
    try {
      const result = await this.invokeContract("get_remaining_balance", {});
      if (
        typeof result !== "string" &&
        typeof result !== "number" &&
        typeof result !== "bigint"
      ) {
        throw new Error("Soroban simulation returned an invalid balance");
      }
      return BigInt(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /**
   * Create a release schedule
   */
  async createProgramReleaseSchedule(
    recipient: string,
    amount: bigint,
    releaseTimestamp: number,
    sourceKeypair: Keypair,
  ): Promise<ProgramReleaseSchedule> {
    this.validateAddress(recipient, "recipient");

    if (amount <= 0n) {
      throw new ValidationError("Amount must be greater than zero", "amount");
    }

    try {
      const result = await this.invokeContract(
        "create_program_release_schedule",
        {
          recipient,
          amount,
          release_timestamp: releaseTimestamp,
        },
        sourceKeypair,
      );
      return this.parseReleaseSchedule(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /**
   * Trigger program releases
   */
  async triggerProgramReleases(sourceKeypair: Keypair): Promise<number> {
    try {
      const result = await this.invokeContract(
        "trigger_program_releases",
        { epoch_id: null },
        sourceKeypair,
      );
      return Number(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /**
   * Query payout history with optional filtering and pagination.
   * Wraps the contract's `query_payout_history(filter, offset, limit)` function.
   * The filter object is shallow-copied before forwarding — it is never mutated.
   */
  async queryPayoutHistory(
    filter: PayoutQueryFilter,
    offset: number,
    limit: number,
  ): Promise<PayoutRecord[]> {
    try {
      const result = await this.invokeContract("query_payout_history", [
        { ...filter },
        offset,
        limit,
      ]);
      return result as PayoutRecord[];
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /**
   * Query release schedules with optional filtering and pagination.
   * Wraps the contract's `query_release_schedules(filter, offset, limit)` function.
   * The filter object is shallow-copied before forwarding — it is never mutated.
   */
  async queryReleaseSchedules(
    filter: ScheduleQueryFilter,
    offset: number,
    limit: number,
  ): Promise<ProgramReleaseSchedule[]> {
    try {
      const result = await this.invokeContract("query_release_schedules", [
        { ...filter },
        offset,
        limit,
      ]);
      return result as ProgramReleaseSchedule[];
    } catch (error) {
      throw this.handleError(error);
    }
  }

  // ---------------------------------------------------------------------
  // Idempotent payouts
  // ---------------------------------------------------------------------

  /**
   * Execute a single payout guarded by an optional idempotency key.
   * Replaying a used key returns the current program state without paying again.
   */
  async singlePayoutIdempotent(
    recipient: string,
    amount: bigint,
    idempotencyKey: string | null | undefined,
    sourceKeypair: Keypair,
  ): Promise<ProgramData> {
    this.validateAddress(recipient, "recipient");
    if (amount <= 0n) {
      throw new ValidationError("Amount must be greater than zero", "amount");
    }
    if (idempotencyKey !== null && idempotencyKey !== undefined) {
      this.validateIdempotencyKey(idempotencyKey);
    }

    try {
      const result = await this.invokeContract(
        "single_payout_idempotent",
        {
          recipient,
          amount,
          idempotency_key: idempotencyKey ?? null,
        },
        sourceKeypair,
      );
      return this.parseProgramData(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /**
   * Execute a batch payout guarded by an idempotency key.
   * Replaying a used key returns the current program state without paying again.
   */
  async batchPayoutIdempotent(
    idempotencyKey: string,
    recipients: string[],
    amounts: bigint[],
    sourceKeypair: Keypair,
  ): Promise<ProgramData> {
    this.validateIdempotencyKey(idempotencyKey);
    this.validateBatchPayoutInputs(recipients, amounts);

    try {
      const result = await this.invokeContract(
        "batch_payout_idempotent",
        { idempotency_key: idempotencyKey, recipients, amounts },
        sourceKeypair,
      );
      return this.parseProgramData(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /** Look up the stored idempotency record for a key, or null if unused. */
  async getIdempotencyKeyStatus(
    idempotencyKey: string,
  ): Promise<IdempotencyRecord | null> {
    try {
      const result = await this.invokeContract("get_idempotency_key_status", {
        idempotency_key: idempotencyKey,
      });
      return this.parseOptionalStruct<IdempotencyRecord>(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  // ---------------------------------------------------------------------
  // Payout splits
  // ---------------------------------------------------------------------

  /** Set or replace a program's payout split configuration. */
  async setSplitConfig(
    programId: string,
    beneficiaries: BeneficiarySplit[],
    sourceKeypair: Keypair,
  ): Promise<SplitConfig> {
    this.validateProgramId(programId);
    if (beneficiaries.length === 0) {
      throw new ValidationError(
        "Beneficiaries array cannot be empty",
        "beneficiaries",
      );
    }
    let totalShares = 0n;
    beneficiaries.forEach((beneficiary, index) => {
      this.validateAddress(
        beneficiary.recipient,
        `beneficiaries[${index}].recipient`,
      );
      if (beneficiary.share_bps <= 0n) {
        throw new ValidationError(
          `Share at index ${index} must be greater than zero`,
          "beneficiaries",
        );
      }
      totalShares += beneficiary.share_bps;
    });
    if (totalShares !== 10_000n) {
      throw new ValidationError(
        "Beneficiary shares must sum to 10000 basis points",
        "beneficiaries",
      );
    }

    try {
      const result = await this.invokeContract(
        "set_split_config",
        { program_id: programId, beneficiaries },
        sourceKeypair,
      );
      return this.parseStruct<SplitConfig>(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /** Fetch a program's split configuration, or null if none is set. */
  async getSplitConfig(programId: string): Promise<SplitConfig | null> {
    this.validateProgramId(programId);
    try {
      const result = await this.invokeContract("get_split_config", {
        program_id: programId,
      });
      return this.parseOptionalStruct<SplitConfig>(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /** Disable a program's split configuration. */
  async disableSplitConfig(
    programId: string,
    sourceKeypair: Keypair,
  ): Promise<void> {
    this.validateProgramId(programId);
    try {
      await this.invokeContract(
        "disable_split_config",
        { program_id: programId },
        sourceKeypair,
      );
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /** Distribute a total amount across the program's active split configuration. */
  async executeSplitPayout(
    programId: string,
    totalAmount: bigint,
    sourceKeypair: Keypair,
  ): Promise<SplitPayoutResult> {
    this.validateProgramId(programId);
    if (totalAmount <= 0n) {
      throw new ValidationError(
        "Amount must be greater than zero",
        "totalAmount",
      );
    }
    try {
      const result = await this.invokeContract(
        "execute_split_payout",
        { program_id: programId, total_amount: totalAmount },
        sourceKeypair,
      );
      return this.parseStruct<SplitPayoutResult>(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /** Preview the per-beneficiary amounts a split payout would distribute. */
  async previewSplit(
    programId: string,
    totalAmount: bigint,
  ): Promise<BeneficiarySplit[]> {
    this.validateProgramId(programId);
    if (totalAmount <= 0n) {
      throw new ValidationError(
        "Amount must be greater than zero",
        "totalAmount",
      );
    }
    try {
      const result = await this.invokeContract("preview_split", {
        program_id: programId,
        total_amount: totalAmount,
      });
      return this.parseStruct<BeneficiarySplit[]>(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  // ---------------------------------------------------------------------
  // Pending claims
  // ---------------------------------------------------------------------

  /** Reserve escrowed funds for a recipient-controlled claim; returns the claim ID. */
  async createPendingClaim(
    programId: string,
    recipient: string,
    amount: bigint,
    claimDeadline: number,
    sourceKeypair: Keypair,
  ): Promise<bigint> {
    this.validateProgramId(programId);
    this.validateAddress(recipient, "recipient");
    if (amount <= 0n) {
      throw new ValidationError("Amount must be greater than zero", "amount");
    }
    try {
      const result = await this.invokeContract(
        "create_pending_claim",
        {
          program_id: programId,
          recipient,
          amount,
          claim_deadline: claimDeadline,
        },
        sourceKeypair,
      );
      return BigInt(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /** Execute a pending claim and transfer its reserved funds. */
  async executeClaim(
    programId: string,
    claimId: bigint | number,
    recipient: string,
    sourceKeypair: Keypair,
  ): Promise<void> {
    this.validateProgramId(programId);
    this.validateAddress(recipient, "recipient");
    try {
      await this.invokeContract(
        "execute_claim",
        {
          program_id: programId,
          claim_id: claimId,
          recipient,
        },
        sourceKeypair,
      );
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /** Cancel a pending claim and return its reserved amount to escrow. */
  async cancelClaim(
    programId: string,
    claimId: bigint | number,
    admin: string,
    sourceKeypair: Keypair,
  ): Promise<void> {
    this.validateProgramId(programId);
    this.validateAddress(admin, "admin");
    try {
      await this.invokeContract(
        "cancel_claim",
        {
          program_id: programId,
          claim_id: claimId,
          admin,
        },
        sourceKeypair,
      );
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /** Fetch a stored claim record. */
  async getClaim(
    programId: string,
    claimId: bigint | number,
  ): Promise<ClaimRecord> {
    this.validateProgramId(programId);
    try {
      const result = await this.invokeContract("get_claim", {
        program_id: programId,
        claim_id: claimId,
      });
      return this.parseClaimRecord(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /** Return the configured default claim window in seconds. */
  async getClaimWindow(): Promise<bigint> {
    try {
      const result = await this.invokeContract("get_claim_window", {});
      return BigInt(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  // ---------------------------------------------------------------------
  // Batch payouts with receipts
  // ---------------------------------------------------------------------

  /** Execute a batch payout and store a Merkle-rooted receipt. */
  async batchPayoutWithReceipt(
    recipients: string[],
    amounts: bigint[],
    merkleRoot: Buffer | Uint8Array | string,
    sourceKeypair: Keypair,
  ): Promise<BatchReceipt> {
    this.validateBatchPayoutInputs(recipients, amounts);
    try {
      const result = await this.invokeContract(
        "batch_payout_with_receipt",
        { recipients, amounts, merkle_root: merkleRoot },
        sourceKeypair,
      );
      return this.parseStruct<BatchReceipt>(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /** Fetch a stored batch receipt by receipt ID, or null if not found. */
  async getBatchReceipt(
    receiptId: bigint | number,
  ): Promise<BatchReceipt | null> {
    try {
      const result = await this.invokeContract("get_batch_receipt", {
        receipt_id: receiptId,
      });
      return this.parseOptionalStruct<BatchReceipt>(result);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  /** Encode positional arguments through the contract spec. */
  protected encodeArguments(
    method: string,
    args: any[],
    _signer: Keypair,
  ): xdr.ScVal[] {
    return this.spec.encodeArgs(
      method,
      this.positionalToNamedArgs(method, args, this.spec),
    );
  }

  /**
   * Spec-driven invoke/simulate pipeline. Accepts named arguments (or
   * positional ones, mapped through the spec), simulates, and either returns
   * the simulated value (read-only or `forceSimulate`) or signs, submits and
   * polls the transaction.
   */
  protected async invokeContract(
    method: string,
    args: Record<string, unknown> | unknown[],
    sourceKeypair?: Keypair,
    contract: Contract = this.contract,
    spec: ContractSpec = this.spec,
    forceSimulate: boolean = false,
  ): Promise<any> {
    try {
      const namedArgs = Array.isArray(args)
        ? this.positionalToNamedArgs(method, args, spec)
        : args;

      // Validate and encode arguments via the contract spec before touching RPC.
      const encodedArgs = spec.encodeArgs(method, namedArgs);

      const signer = sourceKeypair ?? this.config.sourceKeypair;
      if (!signer) {
        throw new ValidationError(
          "A sourceKeypair is required to simulate a Soroban invocation",
          "sourceKeypair",
        );
      }

      const account = await this.server.getAccount(signer.publicKey());
      const transaction = new TransactionBuilder(account, {
        fee: BASE_FEE,
        networkPassphrase: this.config.networkPassphrase,
      })
        .addOperation(contract.call(method, ...encodedArgs))
        .setTimeout(30)
        .build();

      const simulation = await this.server.simulateTransaction(transaction);
      if (SorobanRpc.Api.isSimulationError(simulation)) {
        throw new Error(
          `Soroban simulation failed for ${method}: ${simulation.error}`,
        );
      }

      if (forceSimulate || spec.isReadOnly(method)) {
        if (!simulation.result) {
          throw new Error(`Soroban simulation returned no result for ${method}`);
        }
        return scValToNative(simulation.result.retval);
      }

      const prepared = SorobanRpc.assembleTransaction(
        transaction,
        simulation,
      ).build();
      prepared.sign(signer);
      const submitted = await this.server.sendTransaction(prepared);
      if (submitted.status === "ERROR") {
        const code = transactionResultCode(submitted.errorResult);
        throw new Error(
          `Soroban submission failed for ${method}${code ? ` (${code})` : ""}`,
        );
      }

      const deadline = Date.now() + 30_000;
      while (Date.now() < deadline) {
        const result = await this.server.getTransaction(submitted.hash);
        if (result.status === SorobanRpc.Api.GetTransactionStatus.SUCCESS) {
          return result.returnValue
            ? scValToNative(result.returnValue)
            : undefined;
        }
        if (result.status === SorobanRpc.Api.GetTransactionStatus.FAILED) {
          const code = transactionResultCode(result.resultXdr);
          throw new Error(
            `Soroban transaction failed for ${method}${code ? ` (${code})` : ""}`,
          );
        }
        await new Promise((resolve) => setTimeout(resolve, 1000));
      }
      throw new NetworkError(
        `Timed out waiting for Soroban transaction ${method}`,
      );
    } catch (error: any) {
      if (error.code === "ECONNREFUSED" || error.code === "ETIMEDOUT") {
        throw new NetworkError(
          `Failed to connect to RPC server: ${this.config.rpcUrl}`,
          undefined,
          error,
        );
      }

      if (error.response?.status) {
        throw new NetworkError(
          `RPC request failed with status ${error.response.status}`,
          error.response.status,
          error,
        );
      }

      throw error;
    }
  }

  private positionalToNamedArgs(
    method: string,
    args: unknown[],
    spec: ContractSpec,
  ): Record<string, unknown> {
    const ep = spec.getMethod(method);
    const named: Record<string, unknown> = {};
    ep.parameters.forEach((param, idx) => {
      if (idx < args.length) {
        named[param.name] = args[idx];
      }
    });
    return named;
  }

  private validateProgramId(programId: string): void {
    if (!programId || programId.trim().length === 0) {
      throw new ValidationError("Program ID cannot be empty", "programId");
    }
  }

  private validateBatchPayoutInputs(
    recipients: string[],
    amounts: bigint[],
  ): void {
    if (recipients.length === 0) {
      throw new ValidationError(
        "Recipients array cannot be empty",
        "recipients",
      );
    }

    if (recipients.length !== amounts.length) {
      throw new ValidationError(
        "Recipients and amounts arrays must have the same length",
        "recipients",
      );
    }

    for (let i = 0; i < amounts.length; i++) {
      if (amounts[i] <= 0n) {
        throw new ValidationError(
          `Amount at index ${i} must be greater than zero`,
          "amounts",
        );
      }
    }

    for (let i = 0; i < recipients.length; i++) {
      this.validateAddress(recipients[i], `recipients[${i}]`);
    }
  }

  /**
   * Matches the contract's key rule (issue #2102): 1-128 ASCII characters
   * from [A-Za-z0-9_-]. Rejects before any RPC call.
   */
  private validateIdempotencyKey(key: string): void {
    if (typeof key !== "string" || !/^[A-Za-z0-9_-]{1,128}$/.test(key)) {
      throw createContractError(
        ContractErrorCode.IDEMPOTENCY_KEY_INVALID,
        "key must be 1-128 characters using only letters, digits, '-' and '_'",
      );
    }
  }

  private parseStruct<T>(result: any): T {
    return this.toPlainObject(result) as T;
  }

  private parseOptionalStruct<T>(result: any): T | null {
    if (result === null || result === undefined) {
      return null;
    }
    return this.toPlainObject(result) as T;
  }

  private parseClaimRecord(result: any): ClaimRecord {
    const record = this.toPlainObject(result) as any;
    if (Array.isArray(record?.status) && record.status.length === 1) {
      record.status = record.status[0];
    }
    return record as ClaimRecord;
  }

  private parseProgramData(result: any): ProgramData {
    return this.toPlainObject(result) as ProgramData;
  }

  private parseReleaseSchedule(result: any): ProgramReleaseSchedule {
    return this.toPlainObject(result) as ProgramReleaseSchedule;
  }
}

/**
 * Extract the result code from a failed transaction so failures such as
 * `txBadSeq` are visible in the thrown error message (the SDK examples retry
 * on that code).
 */
function transactionResultCode(
  result: xdr.TransactionResult | undefined,
): string | undefined {
  if (!result) return undefined;
  try {
    return result.result().switch().name;
  } catch {
    return undefined;
  }
}
