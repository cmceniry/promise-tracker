use clap::Parser;

#[derive(Parser)]
pub struct Parameters {
    /// The file(s) and dir(s) to check
    #[clap(short, long = "file")]
    files: Vec<String>,
}

pub fn command(parameters: &Parameters) {
    let tracker = cli::load_tracker(&parameters.files, false);
    let mut agent_names = tracker.get_agent_names();
    agent_names.sort();
    for agent_name in agent_names {
        println!("{}", agent_name);
    }
}
