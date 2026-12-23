import { nativeToScVal, xdr } from '@stellar/stellar-sdk';
import { decodeBountyEscrowEvent, decodeProgramEscrowEvent, EscrowEventInput } from '../index';
import bountyFixtures from './fixtures/bounty-escrow.json';
import programFixtures from './fixtures/program-escrow.json';

function expectedValue(value: unknown): unknown {
  if (value && typeof value === 'object') {
    if ('$bigint' in value) return BigInt((value as { $bigint: string }).$bigint);
    if ('$bytes' in value) return new Uint8Array(Buffer.from((value as { $bytes: string }).$bytes, 'hex'));
    return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, expectedValue(item)]));
  }
  return value;
}
function contractEvent(fixture: { topic: string[]; value: string }): xdr.ContractEvent {
  return new xdr.ContractEvent({
    ext: xdr.ExtensionPoint.fromXDR(Buffer.alloc(4)), contractId: Buffer.alloc(32, 2),
    type: xdr.ContractEventType.contract(),
    body: xdr.ContractEventBody.fromXDR(Buffer.concat([Buffer.alloc(4), new xdr.ContractEventV0({
      topics: fixture.topic.map(topic => xdr.ScVal.fromXDR(topic, 'base64')),
      data: xdr.ScVal.fromXDR(fixture.value, 'base64'),
    }).toXDR()])),
  });
}
function replaceField(fixture: { topic: string[]; value: string }, name: string, value?: xdr.ScVal) {
  const entries = xdr.ScVal.fromXDR(fixture.value, 'base64').map()!
    .filter(entry => entry.key().sym().toString() !== name);
  if (value) entries.push(new xdr.ScMapEntry({ key: xdr.ScVal.scvSymbol(name), val: value }));
  entries.sort((a, b) => a.key().sym().toString().localeCompare(b.key().sym().toString()));
  return { topic: fixture.topic, value: xdr.ScVal.scvMap(entries).toXDR('base64') };
}

for (const [label, fixtures, decode] of [
  ['bounty', bountyFixtures, decodeBountyEscrowEvent],
  ['program', programFixtures, decodeProgramEscrowEvent],
] as const) {
  describe(`${label} event decoding`, () => {
    for (const fixture of fixtures) {
      it.each(['rpc', 'parsed-rpc', 'contract', 'contract-base64'] as const)(`${fixture.name} from %s`, format => {
        const event = contractEvent(fixture);
        const input = format === 'rpc' ? fixture
          : format === 'parsed-rpc' ? { topic: event.body().v0().topics(), value: event.body().v0().data() }
          : format === 'contract' ? event : event.toXDR('base64');
        expect(decode(input)).toEqual({
          kind: 'event', name: fixture.name, version: fixture.version, data: expectedValue(fixture.expected),
        });
      });
    }
    it.each([1, 3, 0xffffffff])('preserves unsupported version %s as unknown', version => {
      const input = replaceField(fixtures[0], 'version', xdr.ScVal.scvU32(version));
      expect(decode(input)).toEqual({ kind: 'unknown', reason: 'unknown_version', topic: label === 'bounty' ? 'init' : 'PrgInit', version, raw: input });
    });
    it('does not parse new-version fields with the old schema', () => {
      const input = replaceField(replaceField(fixtures[0], 'version', xdr.ScVal.scvU32(3)),
        label === 'bounty' ? 'admin' : 'program_id');
      expect(decode(input)).toMatchObject({ kind: 'unknown', reason: 'unknown_version', version: 3 });
    });
    it.each(['new_event', 'toString', '__proto__'])('safely ignores unknown topic %s', topic => {
      const input = { topic: [xdr.ScVal.scvSymbol(topic).toXDR('base64')], value: fixtures[0].value };
      expect(decode(input)).toMatchObject({ kind: 'unknown', reason: 'unknown_topic', raw: input });
    });
    it.each(['garbage', '', null, {}, { topic: [], value: '' }])('does not throw for malformed input %j', input => {
      expect(decode(input as EscrowEventInput)).toMatchObject({ kind: 'unknown', reason: 'malformed' });
    });
    it('requires a V2 version field and its u32 wire type', () => {
      expect(decode(replaceField(fixtures[0], 'version'))).toMatchObject({ kind: 'unknown', reason: 'unknown_version' });
      expect(decode(replaceField(fixtures[0], 'version', nativeToScVal(2n, { type: 'u64' })))).toMatchObject({ kind: 'unknown', reason: 'malformed' });
    });
    it('accepts additive fields without interpreting them', () => {
      expect(decode(replaceField(fixtures[0], 'future', xdr.ScVal.scvString('new')))).toEqual(decode(fixtures[0]));
    });
    it('rejects duplicate map fields and non-contract event types', () => {
      const event = contractEvent(fixtures[0]);
      const entries = event.body().v0().data().map()!;
      event.body().v0().data(xdr.ScVal.scvMap([...entries, entries[0]]));
      expect(decode(event)).toMatchObject({ kind: 'unknown', reason: 'malformed' });
      event.type(xdr.ContractEventType.system());
      expect(decode(event)).toMatchObject({ kind: 'unknown', reason: 'malformed' });
    });
  });
}

describe('wire types and topic layouts', () => {
  const locked = bountyFixtures.find(f => f.name === 'FundsLocked')!;
  it('preserves signed i128 and the maximum u64 without number rounding', () => {
    let input = replaceField(locked, 'amount', nativeToScVal(-(1n << 127n), { type: 'i128' }));
    input = replaceField(input, 'deadline', nativeToScVal((1n << 64n) - 1n, { type: 'u64' }));
    const result = decodeBountyEscrowEvent(input);
    if (result.kind !== 'event' || result.name !== 'FundsLocked') throw new Error('Expected lock');
    const amount: bigint = result.data.amount;
    expect(amount).toBe(-(1n << 127n));
    expect(result.data.deadline).toBe((1n << 64n) - 1n);
  });
  it('rejects numeric and address fields with the wrong XDR type', () => {
    expect(decodeBountyEscrowEvent(replaceField(locked, 'amount', xdr.ScVal.scvU32(5)))).toMatchObject({ kind: 'unknown', reason: 'malformed' });
    expect(decodeBountyEscrowEvent(replaceField(locked, 'depositor', xdr.ScVal.scvString('GFAKE')))).toMatchObject({ kind: 'unknown', reason: 'malformed' });
  });
  it('checks indexed bounty IDs against the payload', () => {
    expect(decodeBountyEscrowEvent({ ...locked, topic: [locked.topic[0]] })).toMatchObject({ kind: 'unknown', reason: 'malformed' });
    expect(decodeBountyEscrowEvent({ ...locked, topic: [locked.topic[0], nativeToScVal(1n, { type: 'u64' }).toXDR('base64')] })).toMatchObject({ kind: 'unknown', reason: 'malformed' });
  });
  it('handles absent/void additive optional correlation fields', () => {
    for (const input of [replaceField(locked, 'correlation_id'), replaceField(locked, 'correlation_id', xdr.ScVal.scvVoid())]) {
      expect(decodeBountyEscrowEvent(input)).toMatchObject({ kind: 'event', data: { correlation_id: null } });
    }
  });
  it('validates enum variants without accepting arbitrary strings', () => {
    const refund = bountyFixtures.find(f => f.name === 'FundsRefunded')!;
    for (const tag of ['AdminApproval', 'DeadlineExpired', 'OracleAttestation']) {
      expect(decodeBountyEscrowEvent(replaceField(refund, 'trigger_type', xdr.ScVal.scvVec([xdr.ScVal.scvSymbol(tag)])))).toMatchObject({ kind: 'event', data: { trigger_type: tag } });
    }
    expect(decodeBountyEscrowEvent(replaceField(refund, 'trigger_type', xdr.ScVal.scvVec([xdr.ScVal.scvSymbol('Future')])))).toMatchObject({ kind: 'unknown' });
  });
  it('distinguishes legacy maintenance from its versioned second topic', () => {
    const legacy = bountyFixtures.find(f => f.name === 'MaintenanceModeChanged')!;
    expect(decodeBountyEscrowEvent(legacy)).toMatchObject({ kind: 'event', version: null });
    expect(decodeBountyEscrowEvent(replaceField(legacy, 'version', xdr.ScVal.scvU32(2)))).toMatchObject({ kind: 'unknown', reason: 'unknown_version' });
    expect(decodeBountyEscrowEvent({ ...legacy, topic: [...legacy.topic, xdr.ScVal.scvSymbol('v3').toXDR('base64')] })).toMatchObject({ kind: 'unknown', reason: 'unknown_topic' });
  });
  it('follows the single SchRel topic emitted in code, not the two-topic doc', () => {
    const schedule = programFixtures.find(f => f.name === 'ScheduleReleasedEvent')!;
    expect(decodeProgramEscrowEvent({ ...schedule, topic: [...schedule.topic, xdr.ScVal.scvString('program-2175').toXDR('base64')] })).toMatchObject({ kind: 'unknown', reason: 'malformed' });
  });
});
