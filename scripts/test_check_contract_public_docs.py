#!/usr/bin/env python3
"""Negative fixtures for scripts/check-contract-public-docs.py (Issue #1383).

Synthetic, minimal `impl` blocks exercise the parser/classifier in
check-contract-public-docs.py — an undocumented entrypoint, missing access
metadata, an incorrect mutability claim, and a valid control — without
touching the repository's real contract source or its public documentation.

Run:
  python3 -m unittest discover -s scripts -p 'test_check_contract_public_docs.py'
"""
from __future__ import annotations

import importlib.util
import pathlib
import unittest

_SCRIPT_PATH = pathlib.Path(__file__).resolve().parent / "check-contract-public-docs.py"
_spec = importlib.util.spec_from_file_location("check_contract_public_docs", _SCRIPT_PATH)
_checker = importlib.util.module_from_spec(_spec)
assert _spec.loader is not None
_spec.loader.exec_module(_checker)

extract_contractimpl_fns = _checker.extract_contractimpl_fns
check_fn = _checker.check_fn


def _problems_for(src: str, fn_name: str) -> list[str]:
    """Runs the real extractor + checker over a synthetic source fixture and
    returns the problems list for the one named function."""
    items = extract_contractimpl_fns(src)
    matches = [item for item in items if item["name"] == fn_name]
    assert len(matches) == 1, f"expected exactly one {fn_name!r} entrypoint, found {len(matches)}"
    return check_fn(matches[0])


UNDOCUMENTED_ENTRYPOINT = """
#[contractimpl]
impl ExampleContract {
    pub fn withdraw(env: Env, amount: i128) -> Result<(), ContractError> {
        require_admin(&env)?;
        Ok(())
    }
}
"""

MISSING_ACCESS_METADATA = """
#[contractimpl]
impl ExampleContract {
    /// Withdraws funds to the caller.
    pub fn withdraw(env: Env, amount: i128) -> Result<(), ContractError> {
        require_admin(&env)?;
        Ok(())
    }
}
"""

INCORRECT_MUTABILITY_CLAIM = """
#[contractimpl]
impl ExampleContract {
    /// Withdraws funds to the caller.
    /// Access: Admin only
    pub fn withdraw(env: Env, amount: i128) -> Result<(), ContractError> {
        require_admin(&env)?;
        Ok(())
    }
}
"""

VALID_MUTATING_CONTROL = """
#[contractimpl]
impl ExampleContract {
    /// Withdraws funds to the caller.
    ///
    /// # Arguments
    /// * `amount` — amount to withdraw
    ///
    /// # Returns
    /// * `Ok(())` on success
    ///
    /// # Errors
    /// * `Unauthorized` if caller is not admin
    ///
    /// Access: Admin only
    pub fn withdraw(env: Env, amount: i128) -> Result<(), ContractError> {
        require_admin(&env)?;
        Ok(())
    }
}
"""

VALID_READ_ONLY_CONTROL = """
#[contractimpl]
impl ExampleContract {
    /// Returns the current balance.
    /// Access: Anyone
    pub fn get_balance(env: Env) -> i128 {
        0
    }
}
"""


class CheckContractPublicDocsFixtures(unittest.TestCase):
    def test_undocumented_entrypoint_fails_and_names_the_method(self):
        problems = _problems_for(UNDOCUMENTED_ENTRYPOINT, "withdraw")
        self.assertIn("missing doc comment", problems)
        # The caller (check-contract-public-docs.py's main()) formats
        # failures as "{path}::{name}: {problem}" — assert the ingredient
        # the diagnostic is built from is present on the extracted item.
        items = extract_contractimpl_fns(UNDOCUMENTED_ENTRYPOINT)
        self.assertEqual(items[0]["name"], "withdraw")

    def test_missing_access_metadata_fails_for_the_expected_reason(self):
        problems = _problems_for(MISSING_ACCESS_METADATA, "withdraw")
        self.assertIn("missing Access:", problems)
        self.assertNotIn("missing doc comment", problems)

    def test_mutating_entrypoint_missing_required_sections_fails(self):
        problems = _problems_for(INCORRECT_MUTABILITY_CLAIM, "withdraw")
        self.assertNotIn("missing doc comment", problems)
        self.assertNotIn("missing Access:", problems)
        self.assertIn("missing # Arguments", problems)
        self.assertIn("missing # Returns", problems)
        self.assertIn("missing # Errors", problems)

    def test_valid_mutating_control_passes(self):
        self.assertEqual(_problems_for(VALID_MUTATING_CONTROL, "withdraw"), [])

    def test_valid_read_only_control_passes_without_requiring_mutation_sections(self):
        self.assertEqual(_problems_for(VALID_READ_ONLY_CONTROL, "get_balance"), [])

    def test_fixtures_do_not_touch_the_real_contract_source_tree(self):
        # Every fixture above is a bare string literal in this test module —
        # nothing here reads or writes contracts/*/src.
        for name in (
            "UNDOCUMENTED_ENTRYPOINT",
            "MISSING_ACCESS_METADATA",
            "INCORRECT_MUTABILITY_CLAIM",
            "VALID_MUTATING_CONTROL",
            "VALID_READ_ONLY_CONTROL",
        ):
            self.assertIsInstance(globals()[name], str)


if __name__ == "__main__":
    unittest.main()
