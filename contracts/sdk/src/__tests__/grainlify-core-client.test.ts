import { Keypair, StrKey } from "@stellar/stellar-sdk";
import { ContractErrorCode, ValidationError } from "../errors";
import { GrainlifyCoreClient } from "../grainlify-core-client";

const CONTRACT_ID = StrKey.encodeContract(Buffer.alloc(32, 7));

describe("GrainlifyCoreClient", () => {
  let client: GrainlifyCoreClient;
  let sourceKeypair: Keypair;

  beforeEach(() => {
    sourceKeypair = Keypair.random();
    client = new GrainlifyCoreClient({
      contractId: CONTRACT_ID,
      rpcUrl: "https://soroban-testnet.stellar.org",
      networkPassphrase: "Test SDF Network ; September 2015",
      sourceKeypair,
    });
  });

  it("creates and reads config snapshots", async () => {
    const internal = client as unknown as { invokeContract: (...args: unknown[]) => Promise<unknown> };
    const invoke = jest.spyOn(internal, "invokeContract");
    invoke.mockResolvedValueOnce(5n);
    await expect(client.createConfigSnapshot(sourceKeypair)).resolves.toBe(5n);
    expect(invoke).toHaveBeenNthCalledWith(1, "create_config_snapshot", [], sourceKeypair);

    invoke.mockResolvedValueOnce([
      [1n, 100n, sourceKeypair.publicKey(), 2, 1, 2, [sourceKeypair.publicKey()]],
    ]);
    await expect(client.listConfigSnapshots(0, 10)).resolves.toEqual([
      {
        id: 1n,
        timestamp: 100n,
        admin: sourceKeypair.publicKey(),
        version: 2,
        previous_version: 1,
        multisig_threshold: 2,
        multisig_signers: [sourceKeypair.publicKey()],
      },
    ]);
    expect(invoke).toHaveBeenNthCalledWith(2, "list_config_snapshots", [0, 10]);

    invoke.mockResolvedValueOnce([2n, 200n, null, 3, null, 0, []]);
    await expect(client.getConfigSnapshot(2n)).resolves.toMatchObject({
      id: 2n,
      admin: null,
      previous_version: null,
      multisig_signers: [],
    });

    invoke.mockResolvedValueOnce(null);
    await expect(client.getConfigSnapshot(99n)).resolves.toBeNull();
  });

  it("compares snapshots and restores/confirms snapshot admin restore", async () => {
    const internal = client as unknown as { invokeContract: (...args: unknown[]) => Promise<unknown> };
    const invoke = jest.spyOn(internal, "invokeContract").mockResolvedValueOnce([
      1n, 2n, true, true, false, true, false, 1, 2,
    ]);

    await expect(client.compareSnapshots(1n, 2n)).resolves.toEqual({
      from_id: 1n,
      to_id: 2n,
      admin_changed: true,
      version_changed: true,
      previous_version_changed: false,
      multisig_threshold_changed: true,
      multisig_signers_changed: false,
      from_version: 1,
      to_version: 2,
    });
    expect(invoke).toHaveBeenCalledWith("compare_snapshots", [1n, 2n]);

    invoke.mockResolvedValueOnce(undefined);
    await client.restoreConfigSnapshot(2n, sourceKeypair);
    expect(invoke).toHaveBeenLastCalledWith("restore_config_snapshot", [2n], sourceKeypair);

    invoke.mockResolvedValueOnce(undefined);
    await client.confirmAdminRestore(2n, sourceKeypair);
    expect(invoke).toHaveBeenLastCalledWith("confirm_admin_restore", [2n], sourceKeypair);
  });

  it("handles config-change timelock proposal lifecycle and delay", async () => {
    const internal = client as unknown as { invokeContract: (...args: unknown[]) => Promise<unknown> };
    const invoke = jest.spyOn(internal, "invokeContract");

    invoke.mockResolvedValueOnce(9n);
    await expect(client.proposeConfigSnapshotRestore(3n, sourceKeypair)).resolves.toBe(9n);

    invoke.mockResolvedValueOnce(120n);
    await expect(client.getConfigChangeStatus(9n)).resolves.toEqual({ remainingSeconds: 120n, ready: false });

    invoke.mockResolvedValueOnce(0n);
    await expect(client.getConfigChangeStatus(9n)).resolves.toEqual({ remainingSeconds: 0n, ready: true });

    invoke.mockResolvedValueOnce(null);
    await expect(client.getConfigChangeStatus(999n)).resolves.toBeNull();

    invoke.mockResolvedValueOnce([9n, 3n, sourceKeypair.publicKey(), 10n, 20n, false, false]);
    await expect(client.getConfigChangeProposal(9n)).resolves.toMatchObject({
      proposal_id: 9n,
      snapshot_id: 3n,
      proposer: sourceKeypair.publicKey(),
      cancelled: false,
      executed: false,
    });

    invoke.mockResolvedValueOnce(undefined);
    await client.executeConfigSnapshotRestore(9n, sourceKeypair);
    expect(invoke).toHaveBeenLastCalledWith("execute_config_snapshot_restore", [9n], sourceKeypair);

    invoke.mockResolvedValueOnce(undefined);
    await client.cancelConfigChange(9n, sourceKeypair);
    expect(invoke).toHaveBeenLastCalledWith("cancel_config_change", [9n], sourceKeypair);

    invoke.mockResolvedValueOnce(21600n);
    await expect(client.getConfigChangeDelay()).resolves.toBe(21600n);

    invoke.mockResolvedValueOnce(undefined);
    await client.setConfigChangeDelay(3600n, sourceKeypair);
    expect(invoke).toHaveBeenLastCalledWith("set_config_change_delay", [3600n], sourceKeypair);
  });

  it("manages deployed-contract registry and clamps pagination at boundary", async () => {
    const internal = client as unknown as { invokeContract: (...args: unknown[]) => Promise<unknown> };
    const invoke = jest.spyOn(internal, "invokeContract");
    const contractAddr = StrKey.encodeContract(Buffer.alloc(32, 8));

    invoke.mockResolvedValueOnce(undefined);
    await client.registerDeployedContract(contractAddr, "core", "GrainlifyCore", 2, sourceKeypair);
    expect(invoke).toHaveBeenNthCalledWith(
      1,
      "register_deployed_contract",
      [contractAddr, "core", "GrainlifyCore", 2],
      sourceKeypair,
    );

    invoke.mockResolvedValueOnce(undefined);
    await client.deregisterDeployedContract(contractAddr, sourceKeypair);
    expect(invoke).toHaveBeenNthCalledWith(2, "deregister_deployed_contract", [contractAddr], sourceKeypair);

    invoke.mockResolvedValueOnce([contractAddr, "core", ["GrainlifyCore"], 2, 77n]);
    await expect(client.getDeployedContract(contractAddr)).resolves.toEqual({
      address: contractAddr,
      name: "core",
      kind: "GrainlifyCore",
      version: 2,
      deployed_at: 77n,
    });

    invoke.mockResolvedValueOnce(null);
    await expect(client.getDeployedContract(contractAddr)).resolves.toBeNull();

    invoke.mockResolvedValueOnce([[contractAddr, "core", ["GrainlifyCore"], 2, 77n]]);
    await expect(client.listDeployedContracts(0, 1)).resolves.toHaveLength(1);

    invoke.mockResolvedValueOnce(2);
    await expect(client.deployedContractCount()).resolves.toBe(2);

    // Boundary: offset == count should not call list_deployed_contracts.
    invoke.mockReset();
    invoke.mockResolvedValueOnce(2); // count
    invoke.mockResolvedValueOnce([
      [StrKey.encodeContract(Buffer.alloc(32, 1)), "a", ["BountyEscrow"], 1, 1n],
      [StrKey.encodeContract(Buffer.alloc(32, 2)), "b", ["ProgramEscrow"], 1, 2n],
    ]);
    await expect(client.fetchAllDeployedContracts(2)).resolves.toHaveLength(2);
    expect(invoke.mock.calls).toEqual([
      ["deployed_contract_count", []],
      ["list_deployed_contracts", [0, 2]],
    ]);

    // offset == count (empty registry) returns [] with no list call.
    invoke.mockReset();
    invoke.mockResolvedValueOnce(0);
    await expect(client.fetchAllDeployedContracts(10)).resolves.toEqual([]);
    expect(invoke).toHaveBeenCalledTimes(1);
  });

  it("reads storage layout and network info", async () => {
    const internal = client as unknown as { invokeContract: (...args: unknown[]) => Promise<unknown> };
    const invoke = jest.spyOn(internal, "invokeContract");
    invoke.mockResolvedValueOnce(true);
    await expect(client.verifyStorageLayout()).resolves.toBe(true);

    invoke.mockResolvedValueOnce(["pubnet", "stellar"]);
    await expect(client.getNetworkInfo()).resolves.toEqual({ chain_id: "pubnet", network_id: "stellar" });

    invoke.mockResolvedValueOnce([null, null]);
    await expect(client.getNetworkInfo()).resolves.toEqual({ chain_id: null, network_id: null });
  });

  it("validates inputs and maps grainlify-core errors", async () => {
    const internal = client as unknown as { invokeContract: (...args: unknown[]) => Promise<unknown> };
    const bad = "not-an-address";

    await expect(client.getDeployedContract(bad)).rejects.toBeInstanceOf(ValidationError);
    await expect(client.listConfigSnapshots(-1 as unknown as number)).rejects.toBeInstanceOf(ValidationError);
    await expect(client.getConfigSnapshot(-1n)).rejects.toBeInstanceOf(ValidationError);

    const invoke = jest.spyOn(internal, "invokeContract");
    invoke.mockRejectedValueOnce(new Error("HostError: Error(Contract, 107)"));
    await expect(client.getConfigSnapshot(1n)).rejects.toMatchObject({
      code: ContractErrorCode.NOT_FOUND,
      contractErrorCode: 107,
    });
  });
});
