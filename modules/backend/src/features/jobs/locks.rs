//! Transaction-level advisory locks, released on commit or rollback.
//!
//! Lock order: the owner first, then the guest total. Taking them in another order can deadlock.

use sqlx::{Postgres, Transaction};
use tracing::error;

use crate::core::error::DomainError;
use crate::features::jobs::model::Owner;

/// The guest total uses the two-integer form of the lock. Postgres keeps those keys apart from the
/// `bigint` ones, so it can't collide with an owner
const GUEST_TOTAL_LOCK: (i32, i32) = (1, 1);

/// Serialises changes that depend on everything the owner has, such as quota checks
pub async fn lock_owner(
  tx: &mut Transaction<'_, Postgres>,
  owner: &Owner,
) -> Result<(), DomainError> {
  sqlx::query_scalar!("SELECT pg_advisory_xact_lock($1)", owner_lock_key(owner))
    .fetch_one(&mut **tx)
    .await
    .inspect_err(|err| error!(%owner, error = %err, "Failed to lock owner"))?;

  Ok(())
}

/// Serialises checks of the storage used by all guests. Call after `lock_owner`
pub async fn lock_guest_total(tx: &mut Transaction<'_, Postgres>) -> Result<(), DomainError> {
  sqlx::query_scalar!(
    "SELECT pg_advisory_xact_lock($1, $2)",
    GUEST_TOTAL_LOCK.0,
    GUEST_TOTAL_LOCK.1,
  )
  .fetch_one(&mut **tx)
  .await
  .inspect_err(|err| error!(error = %err, "Failed to lock guest total"))?;

  Ok(())
}

/// Folds the owner's UUID into a `bigint`. Two owners with the same key would only wait for each
/// other, their usage is still counted separately
fn owner_lock_key(owner: &Owner) -> i64 {
  let id = match owner {
    Owner::User(user_id) => user_id.0,
    Owner::Guest(session_id) => session_id.0,
  };
  let (high, low) = id.as_u64_pair();

  (high ^ low).cast_signed()
}
