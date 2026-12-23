// Run from contracts/sdk: node scripts/regen-event-fixtures.cjs
// The bounty Rust fixture contains schema goldens, not serialized payload bytes.
// Read those pinned types directly, then encode deterministic representative values
// using the Stellar XDR implementation. No Rust build or network is required.
const fs = require('node:fs');
const path = require('node:path');
const { Address, StrKey, nativeToScVal, xdr } = require('@stellar/stellar-sdk');
const root = path.resolve(__dirname, '../../..');
const sdk = path.resolve(__dirname, '..');
const bountySource = 'contracts/bounty_escrow/contracts/escrow/src/event_payload_fixtures.rs';
const programSource = 'contracts/program-escrow/src/types.rs';
const bounty = fs.readFileSync(path.join(root, bountySource), 'utf8');
const program = fs.readFileSync(path.join(root, programSource), 'utf8');
const bountyLib = fs.readFileSync(path.join(root, 'contracts/bounty_escrow/contracts/escrow/src/lib.rs'), 'utf8');
const account = StrKey.encodeEd25519PublicKey(Buffer.alloc(32, 1));
const contract = StrKey.encodeContract(Buffer.alloc(32, 2));
const symbol = value => xdr.ScVal.scvSymbol(value);
function structFields(source, name) {
  const body = source.match(new RegExp(`pub struct ${name} \\{([\\s\\S]*?)\\n\\}`))?.[1];
  if (!body) throw new Error(`Missing struct ${name}`);
  return [...body.matchAll(/pub (\w+):\s*([^,\n]+)/g)].map(([, name, type]) => ({ name, type: type.trim() }));
}
function bountyFields(name) {
  if (name === 'PauseStateChanged') return structFields(bountyLib, name);
  const section = bounty.split(`name: "${name}",`)[1]?.split('    EventPayloadFixture {')[0];
  if (!section) throw new Error(`Missing pinned fixture ${name}`);
  return [...section.matchAll(/name: "(\w+)",\s*ty: "([^"]+)"/g)].map(([, name, type]) => ({ name, type }));
}
function encode(name, type) {
  if (type.startsWith('Option<')) {
    // Exercise Some for bytes/idempotency and None for reason.
    if (name === 'reason') return [xdr.ScVal.scvVoid(), null];
    return encode(name, type.slice(7, -1));
  }
  if (type === 'Address') {
    const value = name.includes('token') || name === 'released_by' ? contract : account;
    return [new Address(value).toScVal(), value];
  }
  if (type === 'u64' || type === 'i128') {
    const value = type === 'u64' ? 9007199254740993n : (1n << 100n) + 123n;
    return [nativeToScVal(value, { type }), { $bigint: value.toString() }];
  }
  if (type === 'u32') {
    const value = name === 'version' ? 2 : 3;
    return [nativeToScVal(value, { type }), value];
  }
  if (type === 'bool') return [xdr.ScVal.scvBool(name !== 'previous_enabled'), name !== 'previous_enabled'];
  if (type === 'String' || type === 'soroban_sdk::String') {
    const value = name === 'program_id' ? 'program-2175' : 'fixture-key';
    return [xdr.ScVal.scvString(value), value];
  }
  if (type === 'Symbol') return [symbol('lock'), 'lock'];
  if (type === 'CorrelationId') {
    const value = Buffer.alloc(32, 7);
    return [xdr.ScVal.scvBytes(value), { $bytes: value.toString('hex') }];
  }
  const variants = { RefundTriggerType: 'DeadlineExpired', FeeOperationType: 'Release' };
  if (variants[type]) return [xdr.ScVal.scvVec([symbol(variants[type])]), variants[type]];
  throw new Error(`Unsupported fixture field ${name}: ${type}`);
}
function fixture(name, topic, fields, source, secondary) {
  const values = new Map();
  const expected = {};
  for (const field of fields) {
    const [value, native] = encode(field.name, field.type);
    values.set(field.name, value);
    if (field.name !== 'version') expected[field.name] = native;
  }
  const topics = [symbol(topic)];
  if (secondary) topics.push(secondary === 'v2' ? symbol('v2') : values.get(secondary));
  const data = xdr.ScVal.scvMap([...values].sort(([a], [b]) => a < b ? -1 : 1)
    .map(([key, val]) => new xdr.ScMapEntry({ key: symbol(key), val })));
  return {
    name, source, fields, version: values.has('version') ? 2 : null,
    topic: topics.map(value => value.toXDR('base64')), value: data.toXDR('base64'), expected,
  };
}
const bountyEvents = [
  ['BountyEscrowInitialized', 'init'], ['FundsLocked', 'f_lock', 'bounty_id'],
  ['FundsReleased', 'f_rel', 'bounty_id'], ['FundsRefunded', 'f_ref', 'bounty_id'],
  ['FeeCollected', 'fee'], ['PauseStateChanged', 'pause', 'operation'],
  ['MaintenanceModeChanged', 'maint'], ['MaintenanceModeChangedV2', 'maint', 'v2'],
].map(([name, topic, secondary]) => fixture(name, topic, bountyFields(name),
  name === 'PauseStateChanged' ? 'contracts/bounty_escrow/contracts/escrow/src/lib.rs' : bountySource, secondary));
const programEvents = [
  ['ProgramInitializedEvent', 'PrgInit'], ['FundsLockedEvent', 'FndsLock'],
  ['PayoutEvent', 'Payout'], ['BatchPayoutEvent', 'BatchPay'], ['ScheduleReleasedEvent', 'SchRel'],
].map(([name, topic]) => fixture(name, topic, structFields(program, name), programSource));
for (const [name, events] of [['bounty-escrow', bountyEvents], ['program-escrow', programEvents]]) {
  fs.writeFileSync(path.join(sdk, 'src/__tests__/fixtures', `${name}.json`), JSON.stringify(events, null, 2) + '\n');
}
