import assert from 'node:assert/strict';
import path from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { Keypair, Transaction } from '@solana/web3.js';
import { getTransactionDecoder } from '@solana/kit';
import { Clock, FailedTransactionMetadata, LiteSVM } from 'litesvm';
import * as c from '../client/index.mjs';

const root = path.dirname(fileURLToPath(import.meta.url));
const SO = process.env.COLDSEAL_SO || path.join(root, '../target/deploy/coldseal.so');
const U = 1_000_000n; // one token, one dollar, one base unit
const BOND = 1n * U;
const ix = c.instructions(c.makeProgram({}));

async function world({ lp = 100_000n * U, keeperKey } = {}) {
  const svm = new LiteSVM();
  svm.addProgramFromFile(c.PROGRAM_ID.toBase58(), SO);
  const account = (key) => svm.getAccount(key.toBase58());
  let slot = 1000n;
  let time = 1_800_000_000n;
  const setClock = () => svm.setClock(new Clock(slot, 0n, 0n, 0n, time));
  setClock();
  const warp = (slots, seconds = 0n) => {
    slot += slots;
    time += seconds;
    setClock();
  };
  const send = (ixs, ...signers) => {
    svm.expireBlockhash();
    const tx = new Transaction().add(...ixs);
    tx.recentBlockhash = svm.latestBlockhash();
    tx.feePayer = signers[0].publicKey;
    tx.sign(...signers);
    const r = svm.sendTransaction(getTransactionDecoder().decode(tx.serialize()));
    if (r instanceof FailedTransactionMetadata) throw new Error(`${r.err()}\n${r.meta().logs().join('\n')}`);
    return r.logs();
  };
  const newKey = () => {
    const k = Keypair.generate();
    svm.airdrop(k.publicKey.toBase58(), 100_000_000_000n);
    return k;
  };
  const admin = newKey();
  const keeper = keeperKey || newKey();
  const mint = Keypair.generate();
  send(c.createMintIxs(admin.publicKey, mint.publicKey, admin.publicKey, Number(svm.minimumBalanceForRentExemption(82n))), admin, mint);
  const fund = (who, amount) =>
    send([c.createAtaIx(admin.publicKey, who.publicKey, mint.publicKey), c.mintToIx(mint.publicKey, c.ata(mint.publicKey, who.publicKey), admin.publicKey, amount)], admin);
  const read = (name, key) => {
    const a = account(key);
    return a.exists && a.data.length ? c.decode(name, a.data) : null;
  };
  const n = (v) => BigInt(v.toString());
  const tokens = (key) => c.tokenAmount(account(key).data);

  send([await ix.initializeConfig({ admin: admin.publicKey, mint: mint.publicKey, oracleAuthority: keeper.publicKey, keepers: [keeper.publicKey], bond: BOND })], admin);
  send([await ix.createMarket({ admin: admin.publicKey, id: 0, symbol: 'SOL-PERP', maxLeverage: 10, maintenanceBps: 500, takerFeeBps: 5, oiCap: 10_000_000n * U, batchSlots: 25, revealSlots: 150 })], admin);
  const market = () => read('Market', c.pdas.market(0));
  const vault = () => read('Vault', c.pdas.vault());

  const price = async (p) => {
    warp(1n, 1n);
    send([await ix.setOraclePrice({ oracleAuthority: keeper.publicKey, id: 0, price: p, publishTime: time })], keeper);
  };
  const traders = [];
  const trader = async (deposit = 1000n * U) => {
    const k = newKey();
    fund(k, deposit);
    send([await ix.initUser({ owner: k.publicKey }), await ix.deposit({ owner: k.publicKey, mint: mint.publicKey, amount: deposit })], k);
    traders.push(k);
    return k;
  };
  const user = (k) => read('UserAccount', c.pdas.user(k.publicKey));
  const collateral = (k) => n(user(k).collateral);
  const position = (k) => user(k).positions[0];

  const toBatchStart = () => {
    const g = n(market().genesis_slot);
    warp(25n - ((slot - g) % 25n));
  };
  const order = (o) => ({ side: 0, limitPrice: 0n, leverage: 5, reduceOnly: false, salt: Keypair.generate().publicKey.toBytes(), ...o });
  const commit = async (k, o) => {
    const batchId = (slot - n(market().genesis_slot)) / 25n;
    const hash = await c.orderHash({ ...o, owner: k.publicKey, market: c.pdas.market(0), batchId });
    send([await ix.commitOrder({ owner: k.publicKey, id: 0, batchId, hash, bond: BOND })], k);
    return batchId;
  };
  const reveal = async (k, batchId, o) => send([await ix.revealOrder({ owner: k.publicKey, id: 0, batchId, ...o })], k);
  const toReveal = () => warp(25n);
  const afterReveal = () => warp(150n);
  const settle = async (batchId, owners) => {
    const rentPayer = read('Batch', c.pdas.batch(c.pdas.market(0), batchId)).rent_payer;
    return send([await ix.settleBatch({ caller: keeper.publicKey, id: 0, batchId, rentPayer, owners: owners.map((k) => k.publicKey) })], keeper);
  };
  /** commit, reveal and settle a set of orders in one batch at `p`. */
  const trade = async (list, p) => {
    toBatchStart();
    let batchId;
    for (const [k, o] of list) batchId = await commit(k, o);
    toReveal();
    for (const [k, o] of list) await reveal(k, batchId, o);
    afterReveal();
    await price(p);
    return settle(batchId, list.map(([k]) => k));
  };

  /** Every token in the vault is accounted for, and no claim exceeds it. */
  const checkBooks = () => {
    const v = vault();
    const parts = [v.pool, v.insurance, v.bonds, v.collateral, v.margin].map(n);
    assert.equal(parts.reduce((a, b) => a + b), tokens(c.pdas.vaultToken()), 'vault tokens match the books');
    assert.equal(traders.reduce((s, k) => s + collateral(k), 0n), n(v.collateral), 'collateral total');
    assert.equal(traders.reduce((s, k) => s + n(position(k).margin), 0n), n(v.margin), 'margin total');
  };

  const provider = newKey();
  fund(provider, lp);
  send([await ix.lpDeposit({ owner: provider.publicKey, mint: mint.publicKey, amount: lp })], provider);
  await price(100n * U);
  return { program: c.makeProgram({ rpcEndpoint: 'http://127.0.0.1' }), svm, admin, keeper, mint, provider, send, warp, price, trader, user, collateral, position, market, vault, order, commit, reveal, settle, trade, toBatchStart, toReveal, afterReveal, checkBooks, read, tokens, n, now: () => time, slot: () => slot };
}

describe('sealed batch orders', () => {
  it('an order may be sealed a few batches ahead, not in the past or too far', async () => {
    const w = await world();
    const a = await w.trader();
    w.toBatchStart();
    const current = (w.slot() - w.n(w.market().genesis_slot)) / 25n;
    const seal = async (batchId) => {
      const hash = await c.orderHash({ ...w.order({ size: U }), owner: a.publicKey, market: c.pdas.market(0), batchId });
      w.send([await c.instructions(w.program).commitOrder({ owner: a.publicKey, id: 0, batchId, hash, bond: 1_000_000n })], a);
    };
    await assert.rejects(seal(current - 1n), /WrongBatch/);
    await assert.rejects(seal(current + 9n), /WrongBatch/);
    await seal(current + 8n);
    w.checkBooks();
  });

  it('commit, reveal, settle; wrong hash and early actions are rejected', async () => {
    const w = await world();
    const a = await w.trader();
    const o = w.order({ size: 2n * U });
    w.toBatchStart();
    const batch = await w.commit(a, o);
    assert.equal(w.collateral(a), 999n * U, 'bond taken');
    await assert.rejects(w.reveal(a, batch, o), /RevealClosed/);
    w.toReveal();
    await assert.rejects(w.reveal(a, batch, { ...o, size: 3n * U }), /BadHash/);
    await w.reveal(a, batch, o);
    assert.equal(w.collateral(a), 1000n * U, 'bond refunded');
    await assert.rejects(w.settle(batch, [a]), /TooEarly/);
    w.afterReveal();
    await assert.rejects(w.settle(batch, [a]), /StaleOracle/, 'needs a price published after sealing');
    await w.price(100n * U);
    const logs = await w.settle(batch, [a]);
    assert.ok(c.parseEvents(logs).some((e) => e.name === 'FillEvent'));
    assert.equal(w.n(w.position(a).size), 2n * U);
    assert.equal(w.n(w.position(a).margin), 40n * U);
    assert.equal(w.collateral(a), 1000n * U - 40n * U - 100_000n, 'margin and 0.05% fee');
    assert.equal(w.read('Batch', c.pdas.batch(c.pdas.market(0), batch)), null, 'batch closed');
    w.checkBooks();
  });

  it('fills the whole batch at one price and respects limits', async () => {
    const w = await world();
    const [a, b, d] = [await w.trader(), await w.trader(), await w.trader()];
    const logs = await w.trade(
      [
        [a, w.order({ size: 1n * U })],
        [b, w.order({ size: 1n * U, side: 1 })],
        [d, w.order({ size: 1n * U, limitPrice: 90n * U })],
      ],
      103n * U,
    );
    const fills = c.parseEvents(logs).filter((e) => e.name === 'FillEvent');
    assert.equal(fills.length, 2);
    assert.deepEqual([...new Set(fills.map((f) => f.data.price.toString()))], [String(103n * U)]);
    assert.equal(w.n(w.position(d).size), 0n, 'limit 90 not filled at 103');
    w.checkBooks();
  });

  it('forfeits the bond of an unrevealed order', async () => {
    const w = await world();
    const a = await w.trader();
    w.toBatchStart();
    const batch = await w.commit(a, w.order({ size: U }));
    const pool = w.n(w.vault().pool);
    w.toReveal();
    w.afterReveal();
    await w.price(100n * U);
    await w.settle(batch, [a]);
    assert.equal(w.collateral(a), 999n * U);
    assert.equal(w.n(w.vault().pool), pool + BOND);
    w.checkBooks();
  });
});

describe('positions', () => {
  it('closes part of a position and pays the profit on that part', async () => {
    const w = await world();
    const a = await w.trader();
    await w.trade([[a, w.order({ size: 4n * U })]], 100n * U);
    const before = w.collateral(a);
    await w.trade([[a, w.order({ size: 1n * U, side: 1, reduceOnly: true })]], 110n * U);
    assert.equal(w.n(w.position(a).size), 3n * U);
    assert.equal(w.n(w.position(a).margin), 60n * U);
    // 20 margin returned + 10 profit - 0.055 fee
    assert.equal(w.collateral(a) - before, 30n * U - 55_000n);
    await w.trade([[a, w.order({ size: 9n * U, side: 1, reduceOnly: true })]], 90n * U);
    assert.equal(w.n(w.position(a).size), 0n);
    w.checkBooks();
  });

  it('liquidates only unhealthy positions', async () => {
    const w = await world();
    const a = await w.trader();
    await w.trade([[a, w.order({ size: 10n * U, leverage: 10 })]], 100n * U);
    const liquidate = async () => w.send([await ix.liquidate({ caller: w.keeper.publicKey, id: 0, owner: a.publicKey, rewardToCaller: false })], w.keeper);
    await w.price(96n * U);
    await assert.rejects(liquidate(), /Healthy/);
    await w.price(94n * U);
    const logs = await liquidate();
    assert.ok(c.parseEvents(logs).some((e) => e.name === 'LiquidationEvent'));
    assert.equal(w.n(w.position(a).size), 0n);
    assert.ok(w.n(w.vault().insurance) > 0n, 'liquidation fee reaches insurance');
    w.checkBooks();
  });

  it('caps a loss at the position margin (gap through liquidation)', async () => {
    const w = await world();
    const a = await w.trader();
    await w.trade([[a, w.order({ size: 10n * U, leverage: 10 })]], 100n * U);
    const free = w.collateral(a);
    await w.price(50n * U);
    w.send([await ix.liquidate({ caller: w.keeper.publicKey, id: 0, owner: a.publicKey, rewardToCaller: false })], w.keeper);
    assert.equal(w.collateral(a), free);
    w.checkBooks();
  });

  it('charges hourly funding to the crowded side', async () => {
    const w = await world();
    const a = await w.trader();
    await w.trade([[a, w.order({ size: 10n * U })]], 100n * U);
    const fund = async () => w.send([await ix.updateFunding({ keeper: w.keeper.publicKey, id: 0 })], w.keeper);
    await assert.rejects(fund(), /TooEarly/);
    w.warp(10n, 3600n);
    await w.price(100n * U);
    await fund();
    assert.equal(w.n(w.market().funding_rate), 100n);
    assert.equal(w.n(w.market().funding_index), 10_000n); // $0.01 per SOL
    const before = w.collateral(a);
    await w.trade([[a, w.order({ size: 10n * U, side: 1, reduceOnly: true })]], 100n * U);
    assert.equal(w.collateral(a) - before, 200n * U - 100_000n - 500_000n, 'margin less funding and fee');
    w.checkBooks();
  });
});

describe('solvency', () => {
  it('pays every winner the same share when the vault is short', async () => {
    const w = await world({ lp: 100n * U });
    const [a, b] = [await w.trader(), await w.trader()];
    await w.trade([[a, w.order({ size: 10n * U })], [b, w.order({ size: 10n * U })]], 100n * U);
    await w.price(120n * U);
    const available = w.n(w.vault().pool) + w.n(w.vault().insurance);
    const paid = [];
    for (const k of [a, b]) {
      const before = w.collateral(k);
      await w.trade([[k, w.order({ size: 10n * U, side: 1, reduceOnly: true })]], 120n * U);
      // minus returned margin, plus the 0.6 fee
      paid.push(w.collateral(k) - before - 200n * U + 600_000n);
      w.checkBooks();
    }
    assert.ok(paid[0] < 200n * U, 'haircut applied');
    assert.ok(paid[0] + paid[1] <= available + 1_200_000n);
    const gap = paid[0] > paid[1] ? paid[0] - paid[1] : paid[1] - paid[0];
    assert.ok(gap < U, `same proportion (${paid.join(' vs ')})`);
  });

  it('keeps the books balanced through a random run', async () => {
    const w = await world({ lp: 500n * U });
    const list = [await w.trader(), await w.trader(), await w.trader()];
    let seed = 7;
    const rand = (m) => (seed = (seed * 48271) % 2147483647) % m;
    let price = 100n * U;
    for (let round = 0; round < 25; round++) {
      price = (price * BigInt(80 + rand(41))) / 100n;
      await w.trade(
        list.map((k) => [k, w.order({ side: rand(2), size: BigInt(1 + rand(8)) * U, leverage: 1 + rand(10), reduceOnly: rand(4) === 0 })]),
        price,
      ).catch((e) => {
        if (!/Insufficient/.test(e.message)) throw e;
      });
      for (const k of list) {
        await (async () => w.send([await ix.liquidate({ caller: w.keeper.publicKey, id: 0, owner: k.publicKey, rewardToCaller: false })], w.keeper))().catch((e) => {
          if (!/Healthy|NoPosition/.test(e.message)) throw e;
        });
      }
      w.checkBooks();
    }
  });

  it('lets users withdraw only free collateral and LPs exit when unused', async () => {
    const w = await world();
    const a = await w.trader();
    await w.trade([[a, w.order({ size: 2n * U })]], 100n * U);
    const withdraw = async (amount) => w.send([await ix.withdraw({ owner: a.publicKey, mint: w.mint.publicKey, amount })], a);
    await assert.rejects(withdraw(1000n * U), /Insufficient/);
    await withdraw(w.collateral(a));
    const shares = w.n(w.read('LpPosition', c.pdas.lp(w.provider.publicKey)).shares);
    w.send([await ix.lpWithdraw({ owner: w.provider.publicKey, mint: w.mint.publicKey, shares })], w.provider);
    assert.ok(w.tokens(c.ata(w.mint.publicKey, w.provider.publicKey)) >= 100_000n * U);
    w.checkBooks();
  });
});

describe('oracle', () => {
  it('rejects zero, old and unauthorized prices', async () => {
    const w = await world();
    const set = async (signer, price, publishTime) => w.send([await ix.setOraclePrice({ oracleAuthority: signer.publicKey, id: 0, price, publishTime })], signer);
    w.warp(1n, 10n);
    await assert.rejects(set(w.keeper, 0n, w.now()), /StaleOracle/);
    await assert.rejects(set(w.keeper, U, w.now() - 100n), /StaleOracle/);
    await assert.rejects(set(w.admin, U, w.now()), /Unauthorized/);
  });
});
