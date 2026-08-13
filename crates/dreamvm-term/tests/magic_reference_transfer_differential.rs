//! Pinned OTP oracle for cross-node magic-reference transfer.
//!
//! OTP sends only the reference identity to another node. The foreign node
//! therefore sees an ordinary reference, while returning that identity to the
//! source node may recover the still-live magic binary. This test runs the
//! exact probe under the `mise.toml`-pinned OTP instead of inferring the law
//! from DREAM's representation.

use std::process::Command;

#[test]
fn otp_cross_node_magic_reference_strips_and_recovers() {
    let origin = format!("dream_magic_transfer_origin_{}", std::process::id());
    let expression = concat!(
        "Cookie=atom_to_list(erlang:get_cookie()),",
        "Peer=peer:random_name(\"dream_magic_transfer_peer\"),",
        "{ok,P,N}=peer:start_link(#{name => Peer,",
        "args => [\"-setcookie\",Cookie],wait_boot => 15000}),",
        "MS=ets:match_spec_compile([{'_',[],[true]}]),",
        "R=erpc:call(N,erlang,hd,[[MS]]),",
        "io:format(\"~p~n\",[{is_reference(MS),",
        "erpc:call(N,ets,is_compiled_ms,[MS]),",
        "is_reference(R),ets:is_compiled_ms(R)}]),",
        "peer:stop(P),halt()."
    );
    let output = Command::new("mise")
        .args([
            "exec",
            "--",
            "erl",
            "-noshell",
            "-sname",
            &origin,
            "-setcookie",
            "dream_magic_transfer_cookie",
            "-eval",
            expression,
        ])
        .output()
        .expect("run the mise-pinned OTP magic-reference oracle");
    assert!(
        output.status.success(),
        "OTP magic-reference oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "{true,false,true,true}"
    );
}
