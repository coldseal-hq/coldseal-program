// Shared Coldseal client used by tests, setup scripts, the keeper and the browser.
import { AnchorProvider, BN, BorshCoder, EventParser, Program } from '@anchor-lang/core';
import { PublicKey, SystemProgram, Transaction } from '@solana/web3.js';
import idl from '../idl/coldseal.json' with { type: 'json' };
import { TOKEN_PROGRAM, ata } from './token.mjs';

export * from './token.mjs';
export { BN, idl };
export const PROGRAM_ID = new PublicKey(idl.address);

const enc = new TextEncoder();
export const u64le = (v) => new Uint8Array(new BN(v.toString()).toArray('le', 8));
const pda = (...seeds) => PublicKey.findProgramAddressSync(seeds, PROGRAM_ID)[0];
export const pdas = {
  config: () => pda(enc.encode('config')),
  vault: () => pda(enc.encode('vault')),
  vaultToken: () => pda(enc.encode('vault_token')),
  market: (id) => pda(enc.encode('market'), Uint8Array.of(id)),
  user: (owner) => pda(enc.encode('user'), owner.toBytes()),
  lp: (owner) => pda(enc.encode('lp'), owner.toBytes()),
  batch: (market, id) => pda(enc.encode('batch'), market.toBytes(), u64le(id)),
  commitment: (market, id, owner) => pda(enc.encode('commit'), market.toBytes(), u64le(id), owner.toBytes()),
};

/** sha256(owner | market | side | size | limit | leverage | reduce_only | salt | batch_id) */
export async function orderHash({ owner, market, side, size, limitPrice, leverage, reduceOnly, salt, batchId }) {
  const parts = [
    owner.toBytes(), market.toBytes(), Uint8Array.of(side), u64le(size), u64le(limitPrice),
    Uint8Array.of(leverage), Uint8Array.of(reduceOnly ? 1 : 0), Uint8Array.from(salt), u64le(batchId),
  ];
  const bytes = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  parts.reduce((o, p) => (bytes.set(p, o), o + p.length), 0);
  return new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
}

export const makeProgram = (connection) =>
  new Program(idl, new AnchorProvider(connection, { publicKey: PublicKey.default }, { commitment: 'confirmed' }));

export const coder = new BorshCoder(idl);
export const decode = (name, data) => coder.accounts.decode(name, Buffer.from(data));
export const parseEvents = (logs) => [...new EventParser(PROGRAM_ID, coder).parseLogs(logs)];

/** Instruction builders. Each returns a Promise<TransactionInstruction>. */
export function instructions(program) {
  const m = program.methods;
  const config = pdas.config();
  const vault = pdas.vault();
  const vaultToken = pdas.vaultToken();
  const funds = (owner, mint) => ({
    owner, config, vault, user: pdas.user(owner), vaultToken, ownerToken: ata(mint, owner), tokenProgram: TOKEN_PROGRAM,
  });
  const lpFunds = (owner, mint) => ({
    owner, config, vault, lp: pdas.lp(owner), vaultToken, ownerToken: ata(mint, owner),
    tokenProgram: TOKEN_PROGRAM, systemProgram: SystemProgram.programId,
  });
  const build = (method, accounts) => method.accountsStrict(accounts).instruction();
  return {
    initializeConfig: ({ admin, mint, oracleAuthority, keepers, bond }) => {
      const list = [0, 1, 2].map((i) => keepers[i] || PublicKey.default);
      return build(m.initializeConfig(oracleAuthority, list, new BN(bond)), {
        admin, config, vault, mint, vaultToken, tokenProgram: TOKEN_PROGRAM, systemProgram: SystemProgram.programId,
      });
    },
    createMarket: ({ admin, id, symbol, maxLeverage, maintenanceBps, takerFeeBps, oiCap, batchSlots, revealSlots }) => {
      const name = new Uint8Array(12);
      name.set(enc.encode(symbol).slice(0, 12));
      return build(
        m.createMarket(id, [...name], maxLeverage, maintenanceBps, takerFeeBps, new BN(oiCap), new BN(batchSlots), new BN(revealSlots)),
        { admin, config, market: pdas.market(id), systemProgram: SystemProgram.programId },
      );
    },
    setOraclePrice: ({ oracleAuthority, id, price, publishTime }) =>
      build(m.setOraclePrice(new BN(price), new BN(publishTime)), { oracleAuthority, config, vault, market: pdas.market(id) }),
    setPaused: ({ admin, paused }) => build(m.setPaused(paused), { admin, config }),
    initUser: ({ owner }) => build(m.initUser(), { owner, user: pdas.user(owner), systemProgram: SystemProgram.programId }),
    deposit: ({ owner, mint, amount }) => build(m.deposit(new BN(amount)), funds(owner, mint)),
    withdraw: ({ owner, mint, amount }) => build(m.withdraw(new BN(amount)), funds(owner, mint)),
    lpDeposit: ({ owner, mint, amount }) => build(m.lpDeposit(new BN(amount)), lpFunds(owner, mint)),
    lpWithdraw: ({ owner, mint, shares }) => build(m.lpWithdraw(new BN(shares)), lpFunds(owner, mint)),
    commitOrder: ({ owner, id, batchId, hash, bond }) => {
      const market = pdas.market(id);
      return build(m.commitOrder(new BN(batchId), [...hash], new BN(bond)), {
        owner, config, vault, market, user: pdas.user(owner), batch: pdas.batch(market, batchId),
        commitment: pdas.commitment(market, batchId, owner), systemProgram: SystemProgram.programId,
      });
    },
    revealOrder: ({ owner, id, batchId, side, size, limitPrice, leverage, reduceOnly, salt }) => {
      const market = pdas.market(id);
      return build(m.revealOrder(side, new BN(size), new BN(limitPrice), leverage, reduceOnly, [...salt]), {
        owner, vault, market, user: pdas.user(owner), commitment: pdas.commitment(market, batchId, owner),
      });
    },
    settleBatch: ({ caller, id, batchId, rentPayer, owners }) => {
      const market = pdas.market(id);
      const rest = owners.flatMap((o) =>
        [pdas.commitment(market, batchId, o), pdas.user(o), o].map((pubkey) => ({ pubkey, isWritable: true, isSigner: false })),
      );
      return m
        .settleBatch(new BN(batchId))
        .accountsStrict({ caller, config, vault, market, batch: pdas.batch(market, batchId), rentPayer })
        .remainingAccounts(rest)
        .instruction();
    },
    updateFunding: ({ keeper, id }) => build(m.updateFunding(), { keeper, config, market: pdas.market(id) }),
    liquidate: ({ caller, id, owner, rewardToCaller = true }) =>
      build(m.liquidate(), {
        caller, vault, market: pdas.market(id), user: pdas.user(owner),
        // An absent optional account is encoded as the program id.
        liquidator: rewardToCaller && !caller.equals(owner) ? pdas.user(caller) : null,
      }),
  };
}

/**
 * Signs, sends and waits by polling (no websocket needed, so it works through
 * the HTTP proxy). `sign` receives the unsigned Transaction and returns the
 * serialized signed bytes.
 */
export async function sendAndPoll(connection, instructionList, feePayer, sign, timeoutMs = 60_000) {
  const tx = new Transaction().add(...instructionList);
  tx.feePayer = feePayer;
  tx.recentBlockhash = (await connection.getLatestBlockhash('confirmed')).blockhash;
  const signature = await connection.sendRawTransaction(await sign(tx), { preflightCommitment: 'confirmed' });
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const { value } = await connection.getSignatureStatuses([signature]);
    const status = value[0];
    if (status?.err) throw new Error(`Transaction failed: ${JSON.stringify(status.err)}`);
    if (status && status.confirmationStatus !== 'processed') return signature;
    await new Promise((resolve) => setTimeout(resolve, 500));
  }
  throw new Error('Transaction was not confirmed in time');
}

/** sendAndPoll for server-side keypairs; the first one pays. */
export const sendWithKeys = (connection, instructionList, signers) =>
  sendAndPoll(connection, instructionList, signers[0].publicKey, (tx) => {
    tx.sign(...signers);
    return tx.serialize();
  });
