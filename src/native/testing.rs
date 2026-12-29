//! `std.testing`: the two calls that act on the running test. The engine runs both
//! (`Vm::test_native`): only it knows the test.

use super::{Host, HostError, Kind, Member, NativeRet, TestOp};

/// The module's callable members.
pub const MEMBERS: &[Member] = &[
    ("cleanup", intercepted, Kind::InterceptTest(TestOp::Cleanup)),
    ("skip", intercepted, Kind::InterceptTest(TestOp::Skip)),
];

/// `Vm::invoke_native` runs a [`Kind::InterceptTest`] member itself, so this never runs.
fn intercepted(_h: &mut dyn Host) -> Result<NativeRet, HostError> {
    Err(HostError {
        message: "std.testing.cleanup/skip are handled by the engine and must not run as natives"
            .into(),
    })
}
