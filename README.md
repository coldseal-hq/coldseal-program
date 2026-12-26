# coldseal-program

The on-chain program for [Coldseal](https://coldseal.xyz): perpetual futures on Solana where orders stay sealed until they are filled.

**Status:** live on devnet with test tokens. Not audited. Not deployed on mainnet.

Devnet program: [`GzK3ruDaTqy9aK6ruYatbBsyVjNFMi1e2XUYPy7H4dcp`](https://explorer.solana.com/address/GzK3ruDaTqy9aK6ruYatbBsyVjNFMi1e2XUYPy7H4dcp?cluster=devnet)

## How an order works

1. **Seal.** `commit_order` stores `sha256(owner, market, side, size, limit, leverage, reduce_only, salt, batch)` and takes a bond.
2. **Open.** After the batch closes, `reveal_order` checks the fields against the hash and returns the bond.
3. **Fill.** After the reveal window, `settle_batch` fills every order in the batch at one oracle price, which must be newer than the window.

An order that is never opened loses its bond to the vault.

## Instructions

| Group | Instructions |
|---|---|
| Admin | `initialize_config`, `create_market`, `set_paused` |
| Funds | `init_user`, `deposit`, `withdraw`, `lp_deposit`, `lp_withdraw` |
| Orders | `commit_order`, `reveal_order`, `settle_batch` |
| Keeper | `set_oracle_price`, `update_funding`, `liquidate` |

## Devnet market settings

| Setting | Value |
|---|---|
| Markets | SOL-PERP, ETH-PERP, BTC-PERP |
| Batch / reveal window | 25 slots / 200 slots |
| Order bond | 1 tUSDC |
| Taker fee | 0.05% |
| Maximum leverage | 10x, isolated margin |
| Maintenance margin | 5% |
| Liquidation fee | 1% of position value, at most what the position returns |
| Funding | hourly, up to 0.01% |

## Build and test

Needs Rust, the Solana CLI (with `cargo build-sbf`) and Node 20 or later.

```sh
npm install
npm run build
npm test
```

The tests run the compiled program in LiteSVM.

To deploy your own copy, generate a new program keypair, update `declare_id!`, `Anchor.toml` and the `address` in `idl/coldseal.json`, then run `solana program deploy` against devnet.

## Layout

- `programs/coldseal/src`: `lib.rs` (instructions), `engine.rs` (position changes), `state.rs` (accounts, haircut), `math.rs` (checked fixed point)
- Risk rules come from [coldseal-percolator](https://github.com/coldseal-hq/coldseal-percolator), pinned by commit
- `client`: instruction builders, order hashing and account decoding
- `idl`: the program interface

## Known limits

- **Trusted oracle.** One authority pushes prices.
- **Haircut is approximate.** Profit owed is netted per market side, so shares are not exactly equal.
- **Optional reveal.** A trader can skip revealing and lose only the bond.
- **LP withdrawals** use the last pushed prices.
- **First caller initializes.** Run setup immediately after deploying and check the admin.
- **Positions belong to the wallet.** A post-quantum key can own an account through the separate [coldseal-quantum](https://github.com/coldseal-hq/coldseal-quantum) program.

## Related

[coldseal-perps](https://github.com/coldseal-hq/coldseal-perps) · [coldseal-percolator](https://github.com/coldseal-hq/coldseal-percolator) · [coldseal-quantum](https://github.com/coldseal-hq/coldseal-quantum)


## License

[Apache-2.0](LICENSE)
