use anchor_lang::prelude::*;

#[error_code]
pub enum ColdError {
    #[msg("Math overflow")]
    Math,
    #[msg("Not authorized")]
    Unauthorized,
    #[msg("The protocol is paused")]
    Paused,
    #[msg("Invalid parameter")]
    BadParam,
    #[msg("Oracle price is zero, old or out of order")]
    StaleOracle,
    #[msg("Not enough free collateral")]
    Insufficient,
    #[msg("Wrong batch for this action")]
    WrongBatch,
    #[msg("The reveal window is not open")]
    RevealClosed,
    #[msg("Revealed order does not match the sealed hash")]
    BadHash,
    #[msg("Already revealed")]
    AlreadyRevealed,
    #[msg("The batch cannot be settled yet")]
    TooEarly,
    #[msg("Invalid account passed to settlement")]
    BadAccount,
    #[msg("Position is healthy")]
    Healthy,
    #[msg("No position in this market")]
    NoPosition,
    #[msg("Vault liquidity is needed to back open positions")]
    VaultInUse,
}
