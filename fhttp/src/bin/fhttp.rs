use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::str::FromStr;
use std::{env, mem};

use anyhow::{Result, anyhow, bail};
use clap::Parser;
use fhttp::Args;
use itertools::Itertools;

use fhttp_core::Client;
use fhttp_core::execution::curl::Curl;
use fhttp_core::execution::execution_order::plan_request_order;
use fhttp_core::path_utils::CanonicalizedPathBuf;
use fhttp_core::{Config, Profile, Profiles, RequestSource};

fn main() -> Result<()> {
    let mut args = Args::parse();
    let files = mem::take(&mut args.files);
    let profile = mem::take(&mut args.profile);
    let profile_file = mem::take(&mut args.profile_file);
    let out = get_target_writer(&args.out)?;
    let config = args.into();

    do_it(files, profile, profile_file, out, config)
}

fn do_it(
    files: Vec<String>,
    profile: Option<String>,
    profile_file: Option<String>,
    mut out: Box<dyn Write>,
    config: Config,
) -> Result<()> {
    let profile = parse_profile(profile, profile_file)?;

    let requests: Vec<RequestSource> = if files.len() == 1 && files[0] == "-" {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        vec![RequestSource::stdin(env::current_dir()?, text)?]
    } else if files.iter().any(|f| f == "-") {
        bail!("Cannot mix reading from stdin (-) and file paths.")
    } else {
        let requested_files = files
            .iter()
            .map(|file| PathBuf::from_str(file).unwrap())
            .collect::<Vec<_>>();

        let tmp = validate_and_parse_files(&requested_files)?;
        check_curl_requested_for_dependencies(&config, &requested_files, &tmp)?;
        tmp
    };

    let mut requests_in_order = plan_request_order(requests, &profile)?;
    let mut response_store = HashMap::new();

    let client = Client::new();

    while let Some(req) = requests_in_order.pop_front() {
        let req = req.replace_variables(&profile, &config, &response_store)?;
        let dependency = req.dependency;
        let req = req.parse()?;
        let path = req.source_path;
        let req = req.request;

        let msg = match config.print_file_paths() {
            true => format!("{}... ", path.to_str()),
            false => format!("{} {}... ", req.method, req.url),
        };

        config.log(1, msg);
        if config.curl() && !dependency {
            println!("\n{}", req.curl());
        } else {
            let resp = client.exec(
                req.method,
                &req.url,
                req.headers,
                req.body,
                req.response_handler,
                config.timeout(),
            )?;
            config.logln(1, format!("{}", resp.status()));

            if !resp.status().is_success() {
                let msg = if resp.body().trim().is_empty() {
                    "no response body"
                } else {
                    resp.body()
                };
                return Err(anyhow!("{}", msg));
            }

            response_store.insert(path.clone(), resp.body().to_string());

            if !dependency {
                writeln!(&mut out, "{}", resp.body())?;
                // println!("{}", resp.body());
            }
        }
    }

    Ok(())
}

fn validate_and_parse_files(files: &[PathBuf]) -> Result<Vec<RequestSource>> {
    let non_existent = files.iter().filter(|it| !it.exists()).collect::<Vec<_>>();

    if !non_existent.is_empty() {
        let msg = non_existent
            .iter()
            .map(|file| format!("'{}' does not exist", file.to_str().unwrap()))
            .join("\n");
        return Err(anyhow!("{}", msg));
    }

    let non_file = files.iter().filter(|it| !it.is_file()).collect::<Vec<_>>();

    if !non_file.is_empty() {
        let msg = non_file
            .iter()
            .map(|file| format!("'{}' is not a file", file.to_str().unwrap()))
            .join("\n");
        return Err(anyhow!("{}", msg));
    }

    let mut ret = vec![];
    for file in files {
        ret.push(RequestSource::from_file(file, false)?);
    }

    Ok(ret)
}

fn check_curl_requested_for_dependencies(
    program: &Config,
    requested_files: &[PathBuf],
    requests: &[RequestSource],
) -> Result<()> {
    use fhttp_core::path_utils;

    if program.curl() {
        let requested_files = requested_files
            .iter()
            .map(|it| path_utils::canonicalize(it))
            .collect::<Result<Vec<CanonicalizedPathBuf>>>()?;
        let dependencies = requests
            .iter()
            .map(|req| Ok((req.source_path.clone(), req.unescaped_dependency_paths()?)))
            .collect::<Result<Vec<(CanonicalizedPathBuf, Vec<CanonicalizedPathBuf>)>>>()?;
        let dependencies = dependencies
            .into_iter()
            .flat_map(|(source, deps)| {
                deps.into_iter()
                    .map(|dep| (dep, source.clone()))
                    .collect::<Vec<_>>()
            })
            .collect::<HashMap<_, _>>();

        for possible_dependency in requested_files {
            if let Some(dependency_of) = dependencies.get(&possible_dependency) {
                return Err(anyhow!(
                    "{}\nis a dependency of\n{}.\nIf you want me to print the curl snippet for both requests you'll need to do them separately.",
                    possible_dependency.to_str(),
                    dependency_of.to_str(),
                ));
            }
        }
    }

    Ok(())
}

fn parse_profile(profile: Option<String>, profile_file: Option<String>) -> Result<Profile> {
    let profile_path = profile_file.map(|it| PathBuf::from_str(&it).unwrap());

    let path = match profile_path {
        Some(profile_path) => match profile_path.exists() {
            true => Ok(profile_path),
            false => Err(anyhow!(
                "file not found: '{}'",
                profile_path.to_str().unwrap()
            )),
        },
        None => {
            let profile_path = PathBuf::from_str("fhttp-config.json").unwrap();
            match profile_path.exists() {
                true => Ok(profile_path),
                false => return Ok(Profile::empty(env::current_dir().unwrap())),
            }
        }
    }?;

    let mut profiles = Profiles::parse(&path)?;
    let mut default = profiles
        .remove("default")
        .unwrap_or_else(|| Profile::empty(&path));
    let profile = match profile {
        Some(ref name) => profiles.remove(name).ok_or_else(|| {
            anyhow!(
                "profile '{}' not found in '{}'",
                name,
                path.to_str().unwrap()
            )
        })?,
        None => Profile::empty(&path),
    };

    default.override_with(profile);
    Ok(default)
}

fn get_target_writer(out: &Option<String>) -> Result<Box<dyn Write>> {
    match out {
        None => Ok(Box::new(std::io::stdout())),
        Some(path) => Ok(Box::new(
            OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(path)?,
        )),
    }
}
