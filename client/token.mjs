// The few SPL Token instructions Coldseal needs (avoids the spl-token package
// and its vulnerable bigint-buffer dependency).
import { PublicKey, SystemProgram, TransactionInstruction } from '@solana/web3.js';

export const TOKEN_PROGRAM = new PublicKey('TokenkegQfeZyiNwAJbNbGKPFXCWuBvf9Ss623VQ5DA');
export const ATA_PROGRAM = new PublicKey('ATokenGPvbdGVxr1b2hvZbsiqW5xWH25efTNsLJA8knL');
export const MINT_SIZE = 82;

const meta = (pubkey, isWritable = false, isSigner = false) => ({ pubkey, isWritable, isSigner });
const u64 = (v) => {
  const b = new Uint8Array(8);
  new DataView(b.buffer).setBigUint64(0, BigInt(v), true);
  return b;
};

export const ata = (mint, owner) =>
  PublicKey.findProgramAddressSync([owner.toBytes(), TOKEN_PROGRAM.toBytes(), mint.toBytes()], ATA_PROGRAM)[0];

export const createAtaIx = (payer, owner, mint) =>
  new TransactionInstruction({
    programId: ATA_PROGRAM,
    keys: [meta(payer, true, true), meta(ata(mint, owner), true), meta(owner), meta(mint), meta(SystemProgram.programId), meta(TOKEN_PROGRAM)],
    data: Buffer.from([1]), // create if missing
  });

export const createMintIxs = (payer, mint, authority, lamports, decimals = 6) => [
  SystemProgram.createAccount({ fromPubkey: payer, newAccountPubkey: mint, lamports, space: MINT_SIZE, programId: TOKEN_PROGRAM }),
  new TransactionInstruction({
    programId: TOKEN_PROGRAM,
    keys: [meta(mint, true)],
    data: Buffer.from([20, decimals, ...authority.toBytes(), 0]), // InitializeMint2
  }),
];

export const mintToIx = (mint, destination, authority, amount) =>
  new TransactionInstruction({
    programId: TOKEN_PROGRAM,
    keys: [meta(mint, true), meta(destination, true), meta(authority, false, true)],
    data: Buffer.from([7, ...u64(amount)]),
  });

export const tokenAmount = (data) => new DataView(data.buffer, data.byteOffset + 64, 8).getBigUint64(0, true);
