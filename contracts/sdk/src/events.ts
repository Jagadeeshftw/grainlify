import { Address, scValToNative, xdr } from '@stellar/stellar-sdk';

/** Raw JSON-RPC getEvents entries and SDK-parsed entries are both accepted. */
export interface RpcEscrowEvent {
  topic: readonly (string | xdr.ScVal)[];
  value: string | xdr.ScVal;
}

/** A string is a base64-encoded ContractEvent, not a standalone ScVal. */
export type EscrowEventInput = xdr.ContractEvent | RpcEscrowEvent | string;

export interface UnknownEscrowEvent {
  kind: 'unknown';
  reason: 'unknown_topic' | 'unknown_version' | 'malformed';
  topic: string | null;
  version: number | null;
  /** Retained for logging/reprocessing after a decoder update. */
  raw: EscrowEventInput;
}

type Reader<T> = (value: xdr.ScVal | undefined) => T;
type Fields = Record<string, Reader<unknown>>;
type DecodedFields<F extends Fields> = { [K in keyof F]: ReturnType<F[K]> };

function requireType(value: xdr.ScVal | undefined, type: string): xdr.ScVal {
  if (!value || value.switch().name !== type) throw new Error(`Expected ${type}`);
  return value;
}

const u64: Reader<bigint> = value => BigInt(requireType(value, 'scvU64').u64().toString());
const i128: Reader<bigint> = value => scValToNative(requireType(value, 'scvI128')) as bigint;
const u32: Reader<number> = value => requireType(value, 'scvU32').u32();
const bool: Reader<boolean> = value => requireType(value, 'scvBool').b();
const string: Reader<string> = value => requireType(value, 'scvString').str().toString();
const symbol: Reader<string> = value => requireType(value, 'scvSymbol').sym().toString();
const address: Reader<string> = value => Address.fromScVal(requireType(value, 'scvAddress')).toString();
const bytes: Reader<Uint8Array> = value => new Uint8Array(requireType(value, 'scvBytes').bytes());

function optional<T>(reader: Reader<T>): Reader<T | null> {
  // Older V2 payloads may predate additive optional fields.
  return value => !value || value.switch().name === 'scvVoid' ? null : reader(value);
}

function enumeration<const T extends readonly string[]>(...variants: T): Reader<T[number]> {
  return value => {
    const items = requireType(value, 'scvVec').vec();
    if (!items || items.length !== 1) throw new Error('Invalid enum');
    const tag = symbol(items[0]);
    if (!variants.includes(tag)) throw new Error('Unknown enum variant');
    return tag;
  };
}

function decodeFields<F extends Fields>(fields: F, payload: Map<string, xdr.ScVal>): DecodedFields<F> {
  const decoded: Record<string, unknown> = {};
  for (const [key, reader] of Object.entries(fields)) decoded[key] = reader(payload.get(key));
  return decoded as DecodedFields<F>;
}

function schema<N extends string, V extends 2 | null, F extends Fields>(
  name: N, version: V, fields: F, secondary?: keyof F | 'v2',
) {
  return {
    version,
    decode(payload: Map<string, xdr.ScVal>, topics: xdr.ScVal[]) {
      if (topics.length !== (secondary ? 2 : 1)) throw new Error('Invalid topic count');
      const data = decodeFields(fields, payload);
      if (secondary === 'v2') {
        if (symbol(topics[1]) !== 'v2') throw new Error('Invalid maintenance topic');
      } else if (secondary && fields[secondary](topics[1]) !== data[secondary]) {
        throw new Error('Topic does not match payload');
      }
      return { kind: 'event' as const, name, version, data };
    },
  };
}

const correlation = { correlation_id: optional(bytes) };
const bountySchemas = {
  init: schema('BountyEscrowInitialized', 2, { admin: address, token: address, timestamp: u64 }),
  f_lock: schema('FundsLocked', 2, {
    bounty_id: u64, amount: i128, depositor: address, deadline: u64, ...correlation,
  }, 'bounty_id'),
  f_rel: schema('FundsReleased', 2, {
    bounty_id: u64, amount: i128, recipient: address, timestamp: u64, ...correlation,
  }, 'bounty_id'),
  f_ref: schema('FundsRefunded', 2, {
    bounty_id: u64, amount: i128, refund_to: address, timestamp: u64,
    trigger_type: enumeration('AdminApproval', 'DeadlineExpired', 'OracleAttestation'), ...correlation,
  }, 'bounty_id'),
  fee: schema('FeeCollected', 2, {
    operation_type: enumeration('Lock', 'Release'), amount: i128, fee_rate: i128,
    fee_fixed: i128, recipient: address, timestamp: u64,
  }),
  // These two legacy schemas have no version field in the authoritative crate.
  pause: schema('PauseStateChanged', null, {
    operation: symbol, paused: bool, admin: address, reason: optional(string), timestamp: u64,
  }, 'operation'),
  maint: schema('MaintenanceModeChanged', null, {
    enabled: bool, reason: optional(string), admin: address, timestamp: u64,
  }),
  'maint:v2': schema('MaintenanceModeChangedV2', 2, {
    previous_enabled: bool, enabled: bool, reason: optional(string), admin: address, timestamp: u64,
  }, 'v2'),
};

const programSchemas = {
  PrgInit: schema('ProgramInitializedEvent', 2, {
    program_id: string, authorized_payout_key: address, token_address: address, total_funds: i128,
  }),
  FndsLock: schema('FundsLockedEvent', 2, {
    program_id: string, amount: i128, remaining_balance: i128,
  }),
  Payout: schema('PayoutEvent', 2, {
    program_id: string, recipient: address, amount: i128, remaining_balance: i128, ...correlation,
  }),
  BatchPay: schema('BatchPayoutEvent', 2, {
    program_id: string, recipient_count: u32, total_amount: i128, remaining_balance: i128,
    idempotency_key: optional(string), ...correlation,
  }),
  SchRel: schema('ScheduleReleasedEvent', 2, {
    program_id: string, schedule_id: u64, recipient: address, amount: i128,
    released_at: u64, released_by: address, ...correlation,
  }),
};

type Schema = { version: 2 | null; decode: (payload: Map<string, xdr.ScVal>, topics: xdr.ScVal[]) => unknown };
type Events<S extends Record<string, Schema>> = ReturnType<S[keyof S]['decode']>;
export type BountyEscrowEvent = Events<typeof bountySchemas> | UnknownEscrowEvent;
export type ProgramEscrowEvent = Events<typeof programSchemas> | UnknownEscrowEvent;

function asScVal(value: string | xdr.ScVal): xdr.ScVal {
  return typeof value === 'string' ? xdr.ScVal.fromXDR(value, 'base64') : value;
}

function unpack(input: EscrowEventInput): { topics: xdr.ScVal[]; data: xdr.ScVal } {
  if (typeof input === 'string') return unpack(xdr.ContractEvent.fromXDR(input, 'base64'));
  if (input instanceof xdr.ContractEvent) {
    if (input.type().name !== 'contract' || input.body().switch() !== 0) {
      throw new Error('Unsupported contract event');
    }
    const body = input.body().v0();
    return { topics: body.topics(), data: body.data() };
  }
  return { topics: input.topic.map(asScVal), data: asScVal(input.value) };
}

function decode<S extends Record<string, Schema>>(input: EscrowEventInput, schemas: S): Events<S> | UnknownEscrowEvent {
  let topic: string | null = null;
  let version: number | null = null;
  const unknown = (reason: UnknownEscrowEvent['reason']): UnknownEscrowEvent => ({
    kind: 'unknown', reason, topic, version, raw: input,
  });
  try {
    const { topics, data } = unpack(input);
    topic = symbol(topics[0]);
    // Dispatch maintenance by its full topic layout, never just its prefix.
    const key = topic === 'maint' && topics.length > 1 ? `${topic}:${symbol(topics[1])}` : topic;
    if (!Object.prototype.hasOwnProperty.call(schemas, key)) return unknown('unknown_topic');
    const selected = schemas[key];
    const entries = requireType(data, 'scvMap').map();
    if (!entries) return unknown('malformed');
    const payload = new Map<string, xdr.ScVal>();
    for (const entry of entries) {
      const name = symbol(entry.key());
      if (payload.has(name)) return unknown('malformed');
      payload.set(name, entry.val());
    }
    if (payload.has('version')) version = u32(payload.get('version'));
    if (version !== selected.version) return unknown('unknown_version');
    return selected.decode(payload, topics) as Events<S>;
  } catch {
    return unknown('malformed');
  }
}

/** Decode the supported bounty-escrow events; never throw for unrecognized input. */
export function decodeBountyEscrowEvent(input: EscrowEventInput): BountyEscrowEvent {
  return decode(input, bountySchemas);
}

/** Decode the supported program-escrow events; never throw for unrecognized input. */
export function decodeProgramEscrowEvent(input: EscrowEventInput): ProgramEscrowEvent {
  return decode(input, programSchemas);
}
