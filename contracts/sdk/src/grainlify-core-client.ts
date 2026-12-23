import {
  Address,
  Keypair,
  nativeToScVal,
  xdr,
} from "@stellar/stellar-sdk";
import {
  ContractError,
  NetworkError,
  ValidationError,
  parseContractError,
  parseContractErrorByCode,
} from "./errors";
import {
  SorobanClientConfig,
  SorobanContractClient,
} from "./soroban-contract-client";

export interface GrainlifyCoreClientConfig extends SorobanClientConfig {}

export type ContractKindName =
  | "BountyEscrow"
  | "ProgramEscrow"
  | "SorobanEscrow"
  | "GrainlifyCore"
  | "ViewFacade"
  | "Other";

export interface ConfigSnapshot {
  id: bigint;
  timestamp: bigint;
  admin: string | null;
  version: number;
  previous_version: number | null;
  multisig_threshold: number;
  multisig_signers: string[];
}

export interface ConfigChangeProposal {
  proposal_id: bigint;
  snapshot_id: bigint;
  proposer: string;
  created_at: bigint;
  execute_after: bigint;
  cancelled: boolean;
  executed: boolean;
}

export interface DeployedContract {
  address: string;
  name: string;
  kind: ContractKindName;
  version: number;
  deployed_at: bigint;
}

export interface SnapshotDiff {
  from_id: bigint;
  to_id: bigint;
  admin_changed: boolean;
  version_changed: boolean;
  previous_version_changed: boolean;
  multisig_threshold_changed: boolean;
  multisig_signers_changed: boolean;
  from_version: number;
  to_version: number;
}

export interface NetworkInfo {
  chain_id: string | null;
  network_id: string | null;
}

export interface StorageLayoutReport {
  ok: boolean;
}

export interface TimelockStatus {
  remainingSeconds: bigint | null;
  ready: boolean;
}

/**
 * Client for grainlify-core config snapshots, config-change timelock,
 * deployed-contract registry, and storage/network inspection.
 */
export class GrainlifyCoreClient extends SorobanContractClient {
  constructor(config: GrainlifyCoreClientConfig) {
    super(config);
  }

  async createConfigSnapshot(sourceKeypair: Keypair): Promise<bigint> {
    return this.toBigInt(
      await this.runWrite("create_config_snapshot", [], sourceKeypair),
      "snapshot_id",
    );
  }

  async listConfigSnapshots(
    offset?: number,
    limit?: number,
  ): Promise<ConfigSnapshot[]> {
    this.validateOptionalU32(offset, "offset");
    this.validateOptionalU32(limit, "limit");
    const result = await this.runRead("list_config_snapshots", [
      offset ?? null,
      limit ?? null,
    ]);
    return this.toArray(result).map((item) => this.parseSnapshot(item));
  }

  async getConfigSnapshot(snapshotId: bigint): Promise<ConfigSnapshot | null> {
    this.validateU64(snapshotId, "snapshotId");
    const result = await this.runRead("get_config_snapshot", [snapshotId]);
    if (result === null || result === undefined) return null;
    return this.parseSnapshot(result);
  }

  async compareSnapshots(fromId: bigint, toId: bigint): Promise<SnapshotDiff> {
    this.validateU64(fromId, "fromId");
    this.validateU64(toId, "toId");
    const value = this.toObject(await this.runRead("compare_snapshots", [fromId, toId]), [
      "from_id",
      "to_id",
      "admin_changed",
      "version_changed",
      "previous_version_changed",
      "multisig_threshold_changed",
      "multisig_signers_changed",
      "from_version",
      "to_version",
    ]);
    return {
      from_id: this.toBigInt(value.from_id, "from_id"),
      to_id: this.toBigInt(value.to_id, "to_id"),
      admin_changed: Boolean(value.admin_changed),
      version_changed: Boolean(value.version_changed),
      previous_version_changed: Boolean(value.previous_version_changed),
      multisig_threshold_changed: Boolean(value.multisig_threshold_changed),
      multisig_signers_changed: Boolean(value.multisig_signers_changed),
      from_version: this.toSafeNumber(value.from_version, "from_version"),
      to_version: this.toSafeNumber(value.to_version, "to_version"),
    };
  }

  async restoreConfigSnapshot(snapshotId: bigint, sourceKeypair: Keypair): Promise<void> {
    this.validateU64(snapshotId, "snapshotId");
    await this.runWrite("restore_config_snapshot", [snapshotId], sourceKeypair);
  }

  async confirmAdminRestore(snapshotId: bigint, sourceKeypair: Keypair): Promise<void> {
    this.validateU64(snapshotId, "snapshotId");
    await this.runWrite("confirm_admin_restore", [snapshotId], sourceKeypair);
  }

  async proposeConfigSnapshotRestore(
    snapshotId: bigint,
    sourceKeypair: Keypair,
  ): Promise<bigint> {
    this.validateU64(snapshotId, "snapshotId");
    return this.toBigInt(
      await this.runWrite("propose_config_snapshot_restore", [snapshotId], sourceKeypair),
      "proposal_id",
    );
  }

  async executeConfigSnapshotRestore(
    proposalId: bigint,
    sourceKeypair: Keypair,
  ): Promise<void> {
    this.validateU64(proposalId, "proposalId");
    await this.runWrite("execute_config_snapshot_restore", [proposalId], sourceKeypair);
  }

  async cancelConfigChange(proposalId: bigint, sourceKeypair: Keypair): Promise<void> {
    this.validateU64(proposalId, "proposalId");
    await this.runWrite("cancel_config_change", [proposalId], sourceKeypair);
  }

  async getConfigChangeStatus(proposalId: bigint): Promise<TimelockStatus | null> {
    this.validateU64(proposalId, "proposalId");
    const result = await this.runRead("get_config_change_status", [proposalId]);
    if (result === null || result === undefined) return null;
    const remainingSeconds = this.toBigInt(result, "remainingSeconds");
    return { remainingSeconds, ready: remainingSeconds === 0n };
  }

  async getConfigChangeProposal(proposalId: bigint): Promise<ConfigChangeProposal | null> {
    this.validateU64(proposalId, "proposalId");
    const result = await this.runRead("get_config_change_proposal", [proposalId]);
    if (result === null || result === undefined) return null;
    const value = this.toObject(result, [
      "proposal_id",
      "snapshot_id",
      "proposer",
      "created_at",
      "execute_after",
      "cancelled",
      "executed",
    ]);
    return {
      proposal_id: this.toBigInt(value.proposal_id, "proposal_id"),
      snapshot_id: this.toBigInt(value.snapshot_id, "snapshot_id"),
      proposer: String(value.proposer),
      created_at: this.toBigInt(value.created_at, "created_at"),
      execute_after: this.toBigInt(value.execute_after, "execute_after"),
      cancelled: Boolean(value.cancelled),
      executed: Boolean(value.executed),
    };
  }

  async getConfigChangeDelay(): Promise<bigint> {
    return this.toBigInt(await this.runRead("get_config_change_delay", []), "config_change_delay");
  }

  async setConfigChangeDelay(delaySeconds: bigint, sourceKeypair: Keypair): Promise<void> {
    this.validateU64(delaySeconds, "delaySeconds");
    await this.runWrite("set_config_change_delay", [delaySeconds], sourceKeypair);
  }

  async registerDeployedContract(
    address: string,
    name: string,
    kind: ContractKindName,
    version: number,
    sourceKeypair: Keypair,
  ): Promise<void> {
    this.validateContractAddress(address, "address");
    if (!name || name.trim().length === 0) {
      throw new ValidationError("name cannot be empty", "name");
    }
    this.validateKind(kind);
    this.validateU32(version, "version");
    await this.runWrite(
      "register_deployed_contract",
      [address, name, kind, version],
      sourceKeypair,
    );
  }

  async deregisterDeployedContract(address: string, sourceKeypair: Keypair): Promise<void> {
    this.validateContractAddress(address, "address");
    await this.runWrite("deregister_deployed_contract", [address], sourceKeypair);
  }

  async getDeployedContract(address: string): Promise<DeployedContract | null> {
    this.validateContractAddress(address, "address");
    const result = await this.runRead("get_deployed_contract", [address]);
    if (result === null || result === undefined) return null;
    return this.parseDeployedContract(result);
  }

  async listDeployedContracts(
    offset?: number,
    limit?: number,
  ): Promise<DeployedContract[]> {
    this.validateOptionalU32(offset, "offset");
    this.validateOptionalU32(limit, "limit");
    const result = await this.runRead("list_deployed_contracts", [
      offset ?? null,
      limit ?? null,
    ]);
    return this.toArray(result).map((item) => this.parseDeployedContract(item));
  }

  async deployedContractCount(): Promise<number> {
    return this.toSafeNumber(await this.runRead("deployed_contract_count", []), "deployed_contract_count");
  }

  /**
   * Fetches all deployed contracts while clamping pagination so the contract's
   * `offset > total` panic is never triggered.
   */
  async fetchAllDeployedContracts(pageSize = 50): Promise<DeployedContract[]> {
    this.validatePageSize(pageSize);
    const count = await this.deployedContractCount();
    if (count === 0) return [];

    const all: DeployedContract[] = [];
    for (let offset = 0; offset < count; offset += pageSize) {
      const limit = Math.min(pageSize, count - offset);
      const page = await this.listDeployedContracts(offset, limit);
      all.push(...page);
      if (page.length < limit) break; // defensive
    }
    return all;
  }

  async verifyStorageLayout(): Promise<boolean> {
    return Boolean(await this.runRead("verify_storage_layout", []));
  }

  async getNetworkInfo(): Promise<NetworkInfo> {
    const result = await this.runRead("get_network_info", []);
    const value = this.toTuple(result, 2, "network_info");
    return {
      chain_id: this.toOptionalString(value[0]),
      network_id: this.toOptionalString(value[1]),
    };
  }

  protected encodeArguments(
    method: string,
    args: unknown[],
    _signer: Keypair,
  ): xdr.ScVal[] {
    const addr = (v: unknown) => Address.fromString(v as string).toScVal();
    const str = (v: unknown) => nativeToScVal(v as string, { type: "string" });
    const u32 = (v: unknown) => nativeToScVal(v as number, { type: "u32" });
    const u64 = (v: unknown) => nativeToScVal(v as bigint, { type: "u64" });
    const optU32 = (v: unknown) =>
      v === null || v === undefined
        ? xdr.ScVal.scvVoid()
        : xdr.ScVal.scvVec([u32(v)]);
    // For Soroban Option<T> the host expects ScVal::Void for None or Vec([value]) for Some.
    const kind = (v: unknown) =>
      xdr.ScVal.scvVec([xdr.ScVal.scvSymbol(v as string)]);

    switch (method) {
      case "create_config_snapshot":
      case "get_config_change_delay":
      case "deployed_contract_count":
      case "verify_storage_layout":
      case "get_network_info":
        return [];
      case "list_config_snapshots":
        return [optU32(args[0]), optU32(args[1])];
      case "get_config_snapshot":
      case "restore_config_snapshot":
      case "confirm_admin_restore":
      case "propose_config_snapshot_restore":
      case "execute_config_snapshot_restore":
      case "cancel_config_change":
      case "get_config_change_status":
      case "get_config_change_proposal":
        return [u64(args[0])];
      case "compare_snapshots":
        return [u64(args[0]), u64(args[1])];
      case "set_config_change_delay":
        return [u64(args[0])];
      case "register_deployed_contract":
        return [addr(args[0]), str(args[1]), kind(args[2]), u32(args[3])];
      case "deregister_deployed_contract":
      case "get_deployed_contract":
        return [addr(args[0])];
      case "list_deployed_contracts":
        return [optU32(args[0]), optU32(args[1])];
      default:
        throw new Error(`No Soroban argument encoder is defined for ${method}`);
    }
  }

  protected isReadOnlyMethod(method: string): boolean {
    return new Set([
      "list_config_snapshots",
      "get_config_snapshot",
      "compare_snapshots",
      "get_config_change_status",
      "get_config_change_proposal",
      "get_config_change_delay",
      "get_deployed_contract",
      "list_deployed_contracts",
      "deployed_contract_count",
      "verify_storage_layout",
      "get_network_info",
    ]).has(method);
  }

  private async runRead(method: string, args: unknown[]): Promise<unknown> {
    try {
      return await this.invokeContract(method, args);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  private async runWrite(
    method: string,
    args: unknown[],
    sourceKeypair: Keypair,
  ): Promise<unknown> {
    try {
      return await this.invokeContract(method, args, sourceKeypair);
    } catch (error) {
      throw this.handleError(error);
    }
  }

  private handleError(error: unknown): Error {
    if (
      error instanceof ValidationError ||
      error instanceof NetworkError ||
      error instanceof ContractError
    ) {
      return error;
    }
    const message = error instanceof Error ? error.message : String(error);
    const code = message.match(/Error\(Contract,\s*(\d+)\)/);
    return code
      ? parseContractErrorByCode(Number(code[1]), "grainlify_core")
      : parseContractError(error);
  }

  private validateU64(value: bigint, field: string): void {
    if (typeof value !== "bigint" || value < 0n || value > (2n ** 64n - 1n)) {
      throw new ValidationError(`${field} must be a non-negative u64 bigint`, field);
    }
  }

  private validateU32(value: number, field: string): void {
    if (!Number.isInteger(value) || value < 0 || value > 0xffffffff) {
      throw new ValidationError(`${field} must be a valid u32`, field);
    }
  }

  private validateOptionalU32(value: number | undefined, field: string): void {
    if (value === undefined) return;
    this.validateU32(value, field);
  }

  private validatePageSize(pageSize: number): void {
    if (!Number.isInteger(pageSize) || pageSize <= 0) {
      throw new ValidationError("pageSize must be a positive integer", "pageSize");
    }
  }

  private validateContractAddress(address: string, field: string): void {
    if (!address || !/^C[A-Z0-9]{55}$/.test(address)) {
      throw new ValidationError(`${field} is not a valid Stellar contract address`, field);
    }
  }

  private validateKind(kind: string): asserts kind is ContractKindName {
    const allowed: ContractKindName[] = [
      "BountyEscrow",
      "ProgramEscrow",
      "SorobanEscrow",
      "GrainlifyCore",
      "ViewFacade",
      "Other",
    ];
    if (!allowed.includes(kind as ContractKindName)) {
      throw new ValidationError(`Invalid contract kind: ${String(kind)}`, "kind");
    }
  }

  private parseSnapshot(value: unknown): ConfigSnapshot {
    const v = this.toObject(value, [
      "id",
      "timestamp",
      "admin",
      "version",
      "previous_version",
      "multisig_threshold",
      "multisig_signers",
    ]);
    return {
      id: this.toBigInt(v.id, "id"),
      timestamp: this.toBigInt(v.timestamp, "timestamp"),
      admin: v.admin === null || v.admin === undefined ? null : String(v.admin),
      version: this.toSafeNumber(v.version, "version"),
      previous_version:
        v.previous_version === null || v.previous_version === undefined
          ? null
          : this.toSafeNumber(v.previous_version, "previous_version"),
      multisig_threshold: this.toSafeNumber(v.multisig_threshold, "multisig_threshold"),
      multisig_signers: this.toArray(v.multisig_signers).map((s) => String(s)),
    };
  }

  private parseDeployedContract(value: unknown): DeployedContract {
    const v = this.toObject(value, [
      "address",
      "name",
      "kind",
      "version",
      "deployed_at",
    ]);
    return {
      address: String(v.address),
      name: String(v.name),
      kind: this.parseKind(v.kind),
      version: this.toSafeNumber(v.version, "version"),
      deployed_at: this.toBigInt(v.deployed_at, "deployed_at"),
    };
  }

  private parseKind(value: unknown): ContractKindName {
    // scValToNative for a unit enum variant may yield ["Variant"] or "Variant" or {name:"Variant"}.
    let name: unknown = value;
    if (Array.isArray(value)) name = value[0];
    if (name && typeof name === "object" && "name" in (name as any)) {
      name = (name as any).name;
    }
    if (typeof name === "symbol") name = (name as any).description ?? String(name);
    const s = String(name);
    const allowed: ContractKindName[] = [
      "BountyEscrow",
      "ProgramEscrow",
      "SorobanEscrow",
      "GrainlifyCore",
      "ViewFacade",
      "Other",
    ];
    if (allowed.includes(s as ContractKindName)) return s as ContractKindName;
    throw new Error(`RPC returned an invalid contract kind: ${s}`);
  }

  private toObject(value: unknown, fields?: string[]): Record<string, unknown> {
    if (Array.isArray(value) && fields) {
      return Object.fromEntries(fields.map((field, index) => [field, value[index]]));
    }
    if (value instanceof Map) {
      return Object.fromEntries(
        [...value.entries()].map(([key, item]) => [String(key), item]),
      );
    }
    if (typeof value === "object" && value !== null) {
      return value as Record<string, unknown>;
    }
    throw new Error("RPC returned an invalid contract record");
  }

  private toTuple(value: unknown, size: number, field: string): unknown[] {
    if (Array.isArray(value) && value.length === size) return value;
    throw new Error(`RPC returned an invalid ${field}`);
  }

  private toArray(value: unknown): unknown[] {
    if (Array.isArray(value)) return value;
    if (value instanceof Map) return [...value.values()];
    throw new Error("RPC returned an invalid contract list");
  }

  private toOptionalString(value: unknown): string | null {
    if (value === null || value === undefined) return null;
    return String(value);
  }

  private toBigInt(value: unknown, field: string): bigint {
    if (typeof value === "bigint" || typeof value === "string") return BigInt(value);
    if (typeof value === "number" && Number.isSafeInteger(value)) return BigInt(value);
    throw new Error(`RPC returned an invalid ${field}`);
  }

  private toSafeNumber(value: unknown, field: string): number {
    if (typeof value === "number" && Number.isSafeInteger(value)) return value;
    if (
      typeof value === "bigint" &&
      value >= BigInt(Number.MIN_SAFE_INTEGER) &&
      value <= BigInt(Number.MAX_SAFE_INTEGER)
    ) {
      return Number(value);
    }
    throw new Error(`RPC returned an invalid ${field}`);
  }
}
