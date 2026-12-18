// Keep checks next to the operation they protect. Format diagnostics only on failure.
macro_rules! fail_if {
    ($condition:expr, $error:expr $(,)?) => {
        if $condition {
            return Err(From::from($error));
        }
    };
}
