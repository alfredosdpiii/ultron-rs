//! Thing admission, role/tick enforcement, and revoke-before-publish reactor invalidation.

pub mod thing;

pub use thing::{
    HttpAdmissionFixture, ThingAdmission, ThingMutationSync, caller_from_principal_map, principal_map_for_caller,
};
