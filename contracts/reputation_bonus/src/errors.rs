use soroban_sdk::contracterror;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum ContractError {
    ArithmeticError = 1,
    InvoiceNotFound = 2,
    IllegalState = 3,
    ConfigErrorUnauthorized = 4,
    ConfigErrorInvalidBonusBps = 5,
    ConfigErrorInvalidMinDiscountRate = 6,
    RateErrorArithmeticUnderflow = 7,
    RateErrorArithmeticOverflow = 8,
    /// Issue #1447: the legacy `init` entry point was called on an
    /// instance that already has an admin (e.g. set by `__constructor`).
    AlreadyInitialized = 9,
}
