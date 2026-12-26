//! Coldseal: peer-to-pool perpetuals with sealed batch orders. Devnet prototype,
//! not audited.
use anchor_lang::prelude::*;
use anchor_lang::AccountsClose;
use anchor_spl::token::{self, Mint, Token, TokenAccount, Transfer};

pub mod engine;
pub mod errors;
pub mod math;
pub mod state;

use errors::ColdError;
use math::*;
use state::*;

declare_id!("GzK3ruDaTqy9aK6ruYatbBsyVjNFMi1e2XUYPy7H4dcp");

/// How far ahead of the current batch an order may be sealed.
const MAX_BATCHES_AHEAD: u64 = 8;

#[program]
pub mod coldseal {
    use super::*;

    pub fn initialize_config(
        ctx: Context<InitializeConfig>,
        oracle_authority: Pubkey,
        keepers: [Pubkey; MAX_KEEPERS],
        bond: u64,
    ) -> Result<()> {
        ctx.accounts.config.set_inner(Config {
            admin: ctx.accounts.admin.key(),
            oracle_authority,
            keepers,
            mint: ctx.accounts.mint.key(),
            bond,
            paused: false,
            bump: ctx.bumps.config,
        });
        let vault = &mut ctx.accounts.vault;
        vault.token_account = ctx.accounts.vault_token.key();
        vault.bump = ctx.bumps.vault;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_market(
        ctx: Context<CreateMarket>,
        id: u8,
        symbol: [u8; 12],
        max_leverage: u8,
        maintenance_bps: u16,
        taker_fee_bps: u16,
        oi_cap: u64,
        batch_slots: u64,
        reveal_slots: u64,
    ) -> Result<()> {
        require!(
            (id as usize) < MAX_MARKETS
                && (1..=10).contains(&max_leverage)
                && maintenance_bps > 0
                && (maintenance_bps as u64) * (max_leverage as u64) < 10_000
                && taker_fee_bps <= 100
                && batch_slots > 0
                && reveal_slots > 0,
            ColdError::BadParam
        );
        let clock = Clock::get()?;
        let m = &mut ctx.accounts.market;
        m.id = id;
        m.symbol = symbol;
        m.max_leverage = max_leverage;
        m.maintenance_bps = maintenance_bps;
        m.taker_fee_bps = taker_fee_bps;
        m.oi_cap = oi_cap;
        m.batch_slots = batch_slots;
        m.reveal_slots = reveal_slots;
        m.genesis_slot = clock.slot;
        m.last_funding = clock.unix_timestamp;
        m.bump = ctx.bumps.market;
        Ok(())
    }

    pub fn set_oracle_price(ctx: Context<SetOraclePrice>, price: u64, publish_time: i64) -> Result<()> {
        let clock = Clock::get()?;
        let m = &mut ctx.accounts.market;
        require!(
            price > 0
                && publish_time > m.publish_time
                && publish_time >= clock.unix_timestamp - 60
                && publish_time <= clock.unix_timestamp + 60,
            ColdError::StaleOracle
        );
        m.price = price;
        m.publish_time = publish_time;
        m.oracle_slot = clock.slot;
        ctx.accounts.vault.books[m.id as usize] = m.book()?;
        Ok(())
    }

    pub fn set_paused(ctx: Context<Admin>, paused: bool) -> Result<()> {
        ctx.accounts.config.paused = paused;
        Ok(())
    }

    pub fn init_user(ctx: Context<InitUser>) -> Result<()> {
        ctx.accounts.user.owner = ctx.accounts.owner.key();
        ctx.accounts.user.bump = ctx.bumps.user;
        Ok(())
    }

    pub fn deposit(ctx: Context<MoveFunds>, amount: u64) -> Result<()> {
        require!(!ctx.accounts.config.paused, ColdError::Paused);
        require!(amount > 0, ColdError::BadParam);
        token::transfer(ctx.accounts.to_vault(), amount)?;
        ctx.accounts.user.collateral = add(ctx.accounts.user.collateral, amount)?;
        ctx.accounts.vault.collateral = add(ctx.accounts.vault.collateral, amount)?;
        Ok(())
    }

    /// Only free collateral can leave; position margin stays locked.
    pub fn withdraw(ctx: Context<MoveFunds>, amount: u64) -> Result<()> {
        require!(amount > 0, ColdError::BadParam);
        require!(ctx.accounts.user.collateral >= amount, ColdError::Insufficient);
        ctx.accounts.user.collateral -= amount;
        ctx.accounts.vault.collateral = sub(ctx.accounts.vault.collateral, amount)?;
        let bump = [ctx.accounts.vault.bump];
        let seeds: &[&[u8]] = &[b"vault", &bump];
        token::transfer(ctx.accounts.from_vault().with_signer(&[seeds]), amount)
    }

    pub fn lp_deposit(ctx: Context<LpFunds>, amount: u64) -> Result<()> {
        require!(!ctx.accounts.config.paused, ColdError::Paused);
        require!(amount > 0, ColdError::BadParam);
        let vault = &mut ctx.accounts.vault;
        // Depositors pay the higher of cash value and value after open PnL.
        let nav = (vault.pool as i128).max(vault.pool as i128 - vault.net_pnl());
        let shares = if vault.total_shares == 0 || nav == 0 {
            require!(vault.total_shares == 0, ColdError::VaultInUse);
            amount
        } else {
            mul_div(amount, vault.total_shares, to_u64(nav as u128)?)?
        };
        require!(shares > 0, ColdError::BadParam);
        vault.total_shares = add(vault.total_shares, shares)?;
        vault.pool = add(vault.pool, amount)?;
        let lp = &mut ctx.accounts.lp;
        lp.owner = ctx.accounts.owner.key();
        lp.bump = ctx.bumps.lp;
        lp.shares = add(lp.shares, shares)?;
        token::transfer(ctx.accounts.to_vault(), amount)
    }

    pub fn lp_withdraw(ctx: Context<LpFunds>, shares: u64) -> Result<()> {
        let vault = &mut ctx.accounts.vault;
        require!(shares > 0 && ctx.accounts.lp.shares >= shares, ColdError::Insufficient);
        let nav = (vault.pool as i128)
            .min(vault.pool as i128 - vault.net_pnl())
            .max(0);
        let amount = mul_div(shares, to_u64(nav as u128)?, vault.total_shares)?;
        vault.pool = sub(vault.pool, amount)?;
        vault.total_shares -= shares;
        ctx.accounts.lp.shares -= shares;
        require!(vault.available() >= vault.owed(), ColdError::VaultInUse);
        let bump = [vault.bump];
        let seeds: &[&[u8]] = &[b"vault", &bump];
        token::transfer(ctx.accounts.from_vault().with_signer(&[seeds]), amount)
    }

    /// Stores only the hash of an order. The bond comes from free collateral.
    pub fn commit_order(ctx: Context<CommitOrder>, batch_id: u64, hash: [u8; 32], bond: u64) -> Result<()> {
        let config = &ctx.accounts.config;
        require!(!config.paused, ColdError::Paused);
        require!(bond == config.bond, ColdError::BadParam);
        let clock = Clock::get()?;
        // A later batch is allowed so a slow wallet approval still lands in time.
        let current = ctx.accounts.market.batch_at(clock.slot);
        require!(
            batch_id >= current && batch_id <= add(current, MAX_BATCHES_AHEAD)?,
            ColdError::WrongBatch
        );
        require!(ctx.accounts.user.collateral >= bond, ColdError::Insufficient);
        ctx.accounts.user.collateral -= bond;
        ctx.accounts.vault.collateral = sub(ctx.accounts.vault.collateral, bond)?;
        ctx.accounts.vault.bonds = add(ctx.accounts.vault.bonds, bond)?;

        let market = ctx.accounts.market.key();
        let owner = ctx.accounts.owner.key();
        let batch = &mut ctx.accounts.batch;
        if batch.commits == 0 {
            batch.market = market;
            batch.batch_id = batch_id;
            batch.rent_payer = owner;
            batch.bump = ctx.bumps.batch;
        }
        batch.commits += 1;
        let c = &mut ctx.accounts.commitment;
        c.owner = owner;
        c.market = market;
        c.batch_id = batch_id;
        c.hash = hash;
        c.bond = bond;
        c.bump = ctx.bumps.commitment;
        Ok(())
    }

    pub fn reveal_order(
        ctx: Context<RevealOrder>,
        side: u8,
        size: u64,
        limit_price: u64,
        leverage: u8,
        reduce_only: bool,
        salt: [u8; 32],
    ) -> Result<()> {
        let market_key = ctx.accounts.market.key();
        let market = &ctx.accounts.market;
        let c = &mut ctx.accounts.commitment;
        require!(!c.revealed, ColdError::AlreadyRevealed);
        let slot = Clock::get()?.slot;
        let open = market.close_slot(c.batch_id)?;
        require!(
            slot >= open && slot < add(open, market.reveal_slots)?,
            ColdError::RevealClosed
        );
        let hash = order_hash(
            &c.owner, &market_key, side, size, limit_price, leverage, reduce_only, &salt, c.batch_id,
        );
        require!(hash == c.hash, ColdError::BadHash);
        require!(
            side <= 1 && size > 0 && leverage >= 1 && leverage <= market.max_leverage,
            ColdError::BadParam
        );
        c.revealed = true;
        c.side = side;
        c.size = size;
        c.limit_price = limit_price;
        c.leverage = leverage;
        c.reduce_only = reduce_only;
        ctx.accounts.vault.bonds = sub(ctx.accounts.vault.bonds, c.bond)?;
        ctx.accounts.vault.collateral = add(ctx.accounts.vault.collateral, c.bond)?;
        ctx.accounts.user.collateral = add(ctx.accounts.user.collateral, c.bond)?;
        c.bond = 0;
        Ok(())
    }

    /// Anyone may call this. Every order in the batch gets the same price.
    /// remaining_accounts: (commitment, user account, owner wallet) per order.
    pub fn settle_batch<'info>(ctx: Context<'info, SettleBatch<'info>>, batch_id: u64) -> Result<()> {
        let clock = Clock::get()?;
        let market_key = ctx.accounts.market.key();
        let paused = ctx.accounts.config.paused;
        let market = &mut ctx.accounts.market;
        let vault = &mut ctx.accounts.vault;
        let batch = &mut ctx.accounts.batch;
        let close_slot = market.close_slot(batch_id)?;
        let reveal_end = add(close_slot, market.reveal_slots)?;
        require!(clock.slot >= reveal_end, ColdError::TooEarly);

        if batch.clearing_price == 0 {
            market.require_fresh(clock.slot)?;
            // The price must be newer than the reveal window, so nobody could choose to reveal after seeing it.
            require!(market.oracle_slot >= reveal_end, ColdError::StaleOracle);
            batch.clearing_price = market.price;
        }
        let price = batch.clearing_price;
        let expired = clock.slot > add(reveal_end, SETTLE_EXPIRY_SLOTS)?;

        let rest = ctx.remaining_accounts;
        require!(rest.len() % 3 == 0, ColdError::BadAccount);
        for group in rest.chunks(3) {
            let (c_info, u_info, owner_info) = (&group[0], &group[1], &group[2]);
            require!(c_info.is_writable && u_info.is_writable && owner_info.is_writable, ColdError::BadAccount);
            let c = Account::<Commitment>::try_from(c_info)?;
            let mut user = Account::<UserAccount>::try_from(u_info)?;
            require!(
                c.market == market_key
                    && c.batch_id == batch_id
                    && user.owner == c.owner
                    && owner_info.key() == c.owner,
                ColdError::BadAccount
            );

            if !c.revealed {
                // Unrevealed orders forfeit their bond to the vault.
                vault.bonds = sub(vault.bonds, c.bond)?;
                vault.pool = add(vault.pool, c.bond)?;
            } else {
                let limit_ok = c.limit_price == 0
                    || if c.side == 0 { price <= c.limit_price } else { price >= c.limit_price };
                let filled = if limit_ok && !expired && !paused {
                    engine::fill(vault, market, &mut user, c.side, c.size, c.leverage, c.reduce_only, price)?
                } else {
                    None
                };
                match filled {
                    Some(f) => emit!(FillEvent {
                        owner: c.owner,
                        market: market_key,
                        batch_id,
                        side: c.side,
                        size: f.size,
                        price,
                        fee: f.fee,
                        pnl: f.closed_pnl,
                    }),
                    None => emit!(OrderCancelled {
                        owner: c.owner,
                        market: market_key,
                        batch_id,
                    }),
                }
                user.exit(&crate::ID)?;
            }
            batch.processed += 1;
            c.close(owner_info.clone())?;
        }

        if batch.processed == batch.commits {
            let payer = &ctx.accounts.rent_payer;
            batch.close(payer.to_account_info())?;
        }
        Ok(())
    }

    pub fn update_funding(ctx: Context<UpdateFunding>) -> Result<()> {
        require!(
            ctx.accounts.config.is_keeper(&ctx.accounts.keeper.key()),
            ColdError::Unauthorized
        );
        let clock = Clock::get()?;
        let market_key = ctx.accounts.market.key();
        let m = &mut ctx.accounts.market;
        require!(clock.unix_timestamp - m.last_funding >= FUNDING_INTERVAL, ColdError::TooEarly);
        m.require_fresh(clock.slot)?;
        let (l, s) = (m.long_size as i128, m.short_size as i128);
        let rate = if l + s == 0 {
            0
        } else {
            to_i64(FUNDING_K as i128 * (l - s) / (l + s))?.clamp(-FUNDING_CAP, FUNDING_CAP)
        };
        let step = to_i64(rate as i128 * m.price as i128 / ONE as i128)?;
        m.funding_index = m.funding_index.checked_add(step).ok_or(ColdError::Math)?;
        m.funding_rate = rate;
        m.last_funding = clock.unix_timestamp;
        emit!(FundingEvent {
            market: market_key,
            rate,
            index: m.funding_index,
        });
        Ok(())
    }

    pub fn liquidate(ctx: Context<Liquidate>) -> Result<()> {
        let clock = Clock::get()?;
        let market_key = ctx.accounts.market.key();
        let market = &mut ctx.accounts.market;
        let vault = &mut ctx.accounts.vault;
        let user = &mut ctx.accounts.user;
        market.require_fresh(clock.slot)?;
        let pos = user.positions[market.id as usize];
        require!(pos.size > 0, ColdError::NoPosition);
        let price = market.price;
        let value = notional(pos.size, price)?;
        let equity = pos.margin as i128 + pos.pnl(price)? - pos.funding_due(market.funding_index);
        require!(equity < bps(value, market.maintenance_bps)? as i128, ColdError::Healthy);

        let before = user.collateral;
        let closed = engine::close(vault, market, user, pos.size, price)?;
        // The fee comes only from what this position returned.
        let returned = sub(user.collateral, before)?;
        let fee = bps(value, LIQ_FEE_BPS)?.min(returned);
        user.collateral -= fee;
        let reward = fee / 2;
        vault.collateral = sub(vault.collateral, fee - reward)?;
        vault.insurance = add(vault.insurance, fee - reward)?;
        // A trader liquidating itself keeps the reward.
        match ctx.accounts.liquidator.as_mut() {
            Some(l) => l.collateral = add(l.collateral, reward)?,
            None => {
                vault.collateral = sub(vault.collateral, reward)?;
                vault.insurance = add(vault.insurance, reward)?;
            }
        }
        emit!(LiquidationEvent {
            owner: user.owner,
            market: market_key,
            size: pos.size,
            price,
            pnl: closed.pnl,
            fee,
        });
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub fn order_hash(
    owner: &Pubkey,
    market: &Pubkey,
    side: u8,
    size: u64,
    limit_price: u64,
    leverage: u8,
    reduce_only: bool,
    salt: &[u8; 32],
    batch_id: u64,
) -> [u8; 32] {
    solana_sha256_hasher::hashv(&[
        owner.as_ref(),
        market.as_ref(),
        &[side],
        &size.to_le_bytes(),
        &limit_price.to_le_bytes(),
        &[leverage],
        &[reduce_only as u8],
        salt,
        &batch_id.to_le_bytes(),
    ])
    .to_bytes()
}

#[derive(Accounts)]
pub struct InitializeConfig<'info> {
    #[account(mut)]
    pub admin: Signer<'info>,
    #[account(init, payer = admin, space = 8 + Config::INIT_SPACE, seeds = [b"config"], bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(init, payer = admin, space = 8 + Vault::INIT_SPACE, seeds = [b"vault"], bump)]
    pub vault: Box<Account<'info, Vault>>,
    #[account(constraint = mint.decimals == 6 @ ColdError::BadParam)]
    pub mint: Box<Account<'info, Mint>>,
    #[account(init, payer = admin, seeds = [b"vault_token"], bump, token::mint = mint, token::authority = vault)]
    pub vault_token: Box<Account<'info, TokenAccount>>,
    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
#[instruction(id: u8)]
pub struct CreateMarket<'info> {
    #[account(mut)]
    pub admin: Signer<'info>,
    #[account(seeds = [b"config"], bump = config.bump, has_one = admin @ ColdError::Unauthorized)]
    pub config: Box<Account<'info, Config>>,
    #[account(init, payer = admin, space = 8 + Market::INIT_SPACE, seeds = [b"market".as_ref(), &[id]], bump)]
    pub market: Box<Account<'info, Market>>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct SetOraclePrice<'info> {
    pub oracle_authority: Signer<'info>,
    #[account(seeds = [b"config"], bump = config.bump, has_one = oracle_authority @ ColdError::Unauthorized)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut, seeds = [b"vault"], bump = vault.bump)]
    pub vault: Box<Account<'info, Vault>>,
    #[account(mut, seeds = [b"market".as_ref(), &[market.id]], bump = market.bump)]
    pub market: Box<Account<'info, Market>>,
}

#[derive(Accounts)]
pub struct Admin<'info> {
    pub admin: Signer<'info>,
    #[account(mut, seeds = [b"config"], bump = config.bump, has_one = admin @ ColdError::Unauthorized)]
    pub config: Box<Account<'info, Config>>,
}

#[derive(Accounts)]
pub struct InitUser<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(init, payer = owner, space = 8 + UserAccount::INIT_SPACE, seeds = [b"user", owner.key().as_ref()], bump)]
    pub user: Box<Account<'info, UserAccount>>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct MoveFunds<'info> {
    pub owner: Signer<'info>,
    #[account(seeds = [b"config"], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut, seeds = [b"vault"], bump = vault.bump)]
    pub vault: Box<Account<'info, Vault>>,
    #[account(mut, seeds = [b"user", owner.key().as_ref()], bump = user.bump, has_one = owner)]
    pub user: Box<Account<'info, UserAccount>>,
    #[account(mut, address = vault.token_account)]
    pub vault_token: Box<Account<'info, TokenAccount>>,
    #[account(mut, token::mint = config.mint, token::authority = owner)]
    pub owner_token: Box<Account<'info, TokenAccount>>,
    pub token_program: Program<'info, Token>,
}

impl<'info> MoveFunds<'info> {
    fn to_vault(&self) -> CpiContext<'_, '_, '_, 'info, Transfer<'info>> {
        CpiContext::new(
            self.token_program.key(),
            Transfer {
                from: self.owner_token.to_account_info(),
                to: self.vault_token.to_account_info(),
                authority: self.owner.to_account_info(),
            },
        )
    }
    fn from_vault(&self) -> CpiContext<'_, '_, '_, 'info, Transfer<'info>> {
        CpiContext::new(
            self.token_program.key(),
            Transfer {
                from: self.vault_token.to_account_info(),
                to: self.owner_token.to_account_info(),
                authority: self.vault.to_account_info(),
            },
        )
    }
}

#[derive(Accounts)]
pub struct LpFunds<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(seeds = [b"config"], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut, seeds = [b"vault"], bump = vault.bump)]
    pub vault: Box<Account<'info, Vault>>,
    #[account(init_if_needed, payer = owner, space = 8 + LpPosition::INIT_SPACE, seeds = [b"lp", owner.key().as_ref()], bump)]
    pub lp: Box<Account<'info, LpPosition>>,
    #[account(mut, address = vault.token_account)]
    pub vault_token: Box<Account<'info, TokenAccount>>,
    #[account(mut, token::mint = config.mint, token::authority = owner)]
    pub owner_token: Box<Account<'info, TokenAccount>>,
    pub token_program: Program<'info, Token>,
    pub system_program: Program<'info, System>,
}

impl<'info> LpFunds<'info> {
    fn to_vault(&self) -> CpiContext<'_, '_, '_, 'info, Transfer<'info>> {
        CpiContext::new(
            self.token_program.key(),
            Transfer {
                from: self.owner_token.to_account_info(),
                to: self.vault_token.to_account_info(),
                authority: self.owner.to_account_info(),
            },
        )
    }
    fn from_vault(&self) -> CpiContext<'_, '_, '_, 'info, Transfer<'info>> {
        CpiContext::new(
            self.token_program.key(),
            Transfer {
                from: self.vault_token.to_account_info(),
                to: self.owner_token.to_account_info(),
                authority: self.vault.to_account_info(),
            },
        )
    }
}

#[derive(Accounts)]
#[instruction(batch_id: u64)]
pub struct CommitOrder<'info> {
    #[account(mut)]
    pub owner: Signer<'info>,
    #[account(seeds = [b"config"], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut, seeds = [b"vault"], bump = vault.bump)]
    pub vault: Box<Account<'info, Vault>>,
    #[account(seeds = [b"market".as_ref(), &[market.id]], bump = market.bump)]
    pub market: Box<Account<'info, Market>>,
    #[account(mut, seeds = [b"user", owner.key().as_ref()], bump = user.bump, has_one = owner)]
    pub user: Box<Account<'info, UserAccount>>,
    #[account(init_if_needed, payer = owner, space = 8 + Batch::INIT_SPACE,
        seeds = [b"batch", market.key().as_ref(), &batch_id.to_le_bytes()], bump)]
    pub batch: Box<Account<'info, Batch>>,
    #[account(init, payer = owner, space = 8 + Commitment::INIT_SPACE,
        seeds = [b"commit", market.key().as_ref(), &batch_id.to_le_bytes(), owner.key().as_ref()], bump)]
    pub commitment: Box<Account<'info, Commitment>>,
    pub system_program: Program<'info, System>,
}

#[derive(Accounts)]
pub struct RevealOrder<'info> {
    pub owner: Signer<'info>,
    #[account(mut, seeds = [b"vault"], bump = vault.bump)]
    pub vault: Box<Account<'info, Vault>>,
    #[account(seeds = [b"market".as_ref(), &[market.id]], bump = market.bump)]
    pub market: Box<Account<'info, Market>>,
    #[account(mut, seeds = [b"user", owner.key().as_ref()], bump = user.bump, has_one = owner)]
    pub user: Box<Account<'info, UserAccount>>,
    #[account(mut, has_one = owner, has_one = market)]
    pub commitment: Box<Account<'info, Commitment>>,
}

#[derive(Accounts)]
#[instruction(batch_id: u64)]
pub struct SettleBatch<'info> {
    pub caller: Signer<'info>,
    #[account(seeds = [b"config"], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut, seeds = [b"vault"], bump = vault.bump)]
    pub vault: Box<Account<'info, Vault>>,
    #[account(mut, seeds = [b"market".as_ref(), &[market.id]], bump = market.bump)]
    pub market: Box<Account<'info, Market>>,
    #[account(mut, seeds = [b"batch", market.key().as_ref(), &batch_id.to_le_bytes()], bump = batch.bump)]
    pub batch: Box<Account<'info, Batch>>,
    /// CHECK: receives the batch account rent; must be who paid it.
    #[account(mut, address = batch.rent_payer)]
    pub rent_payer: UncheckedAccount<'info>,
}

#[derive(Accounts)]
pub struct UpdateFunding<'info> {
    pub keeper: Signer<'info>,
    #[account(seeds = [b"config"], bump = config.bump)]
    pub config: Box<Account<'info, Config>>,
    #[account(mut, seeds = [b"market".as_ref(), &[market.id]], bump = market.bump)]
    pub market: Box<Account<'info, Market>>,
}

#[derive(Accounts)]
pub struct Liquidate<'info> {
    pub caller: Signer<'info>,
    #[account(mut, seeds = [b"vault"], bump = vault.bump)]
    pub vault: Box<Account<'info, Vault>>,
    #[account(mut, seeds = [b"market".as_ref(), &[market.id]], bump = market.bump)]
    pub market: Box<Account<'info, Market>>,
    #[account(mut, seeds = [b"user", user.owner.as_ref()], bump = user.bump)]
    pub user: Box<Account<'info, UserAccount>>,
    /// The caller's own user account, if it wants the reward.
    #[account(mut, seeds = [b"user", caller.key().as_ref()], bump = liquidator.bump,
        constraint = liquidator.key() != user.key() @ ColdError::BadAccount)]
    pub liquidator: Option<Box<Account<'info, UserAccount>>>,
}

#[event]
pub struct FillEvent {
    pub owner: Pubkey,
    pub market: Pubkey,
    pub batch_id: u64,
    pub side: u8,
    pub size: u64,
    pub price: u64,
    pub fee: u64,
    pub pnl: i64,
}

#[event]
pub struct OrderCancelled {
    pub owner: Pubkey,
    pub market: Pubkey,
    pub batch_id: u64,
}

#[event]
pub struct LiquidationEvent {
    pub owner: Pubkey,
    pub market: Pubkey,
    pub size: u64,
    pub price: u64,
    pub pnl: i64,
    pub fee: u64,
}

#[event]
pub struct FundingEvent {
    pub market: Pubkey,
    pub rate: i64,
    pub index: i64,
}
