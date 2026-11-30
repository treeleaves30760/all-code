//! Fixtures shared by the launch submodules' tests.

use super::LaunchSpec;

pub(super) fn empty_spec() -> LaunchSpec {
    LaunchSpec::for_test()
}
