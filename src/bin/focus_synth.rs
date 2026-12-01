use std::process;

fn main() {
    match rawpicker::focus_synth::run_all_synth_tests() {
        Ok(true) => process::exit(0),
        Ok(false) => {
            eprintln!("One or more focus_synth tests FAILED.");
            process::exit(1);
        }
        Err(err) => {
            eprintln!("Error: {err}");
            process::exit(1);
        }
    }
}
