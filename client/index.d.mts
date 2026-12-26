import type { PublicKey, TransactionInstruction } from "@solana/web3.js";
export function ata(mint: PublicKey, owner: PublicKey): PublicKey;
export function createAtaIx(payer: PublicKey, owner: PublicKey, mint: PublicKey): TransactionInstruction;
export function mintToIx(mint: PublicKey, destination: PublicKey, authority: PublicKey, amount: bigint): TransactionInstruction;
export function sendWithKeys(connection: import("@solana/web3.js").Connection, instructions: TransactionInstruction[], signers: import("@solana/web3.js").Keypair[]): Promise<string>;
