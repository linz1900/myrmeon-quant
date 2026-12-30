//! Report economic changes as decimal flags, without requesting an order.
use myrmeon_strategy::{serve, Error};

fn main() -> Result<(), Error> {
    serve("economic_callback", 1, |step| {
        // A successful idle decision still acknowledges the account snapshot.
        let idle = step.raw("sample")? == 103 * 100_000_000;
        let flag = |value: bool| (!idle).then(|| u8::from(value).to_string());
        Ok([
            ("sample".into(), (!idle).then(|| step.inputs["sample"].clone())),
            (
                "snapshot".into(),
                flag(step.raw("previous_initialized")? == 0),
            ),
            ("position_changed".into(), flag(step.changed("settled")?)),
            ("fees_changed".into(), flag(step.changed("fees")?)),
        ]
        .into())
    })
}
