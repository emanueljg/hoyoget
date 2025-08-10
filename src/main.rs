use std::{any::Any, env::{self, current_dir}, ffi::OsStr, fmt::Debug, fs::{self, create_dir_all, File, OpenOptions}, io::{ BufRead, Read, Seek, SeekFrom}, iter::{empty, once, Chain, Once}, ops::Deref, os::unix::fs::MetadataExt, path::PathBuf, sync::{Arc, Mutex}, thread::{JoinHandle, Scope, ScopedJoinHandle}};
use log::{info, error};
use reqwest::{self, blocking, header::{HeaderValue, CONTENT_LENGTH, RANGE}};
use zip::{unstable::stream::ZipStreamReader, ZipArchive};
use std::io::BufReader;
use serde::Deserialize;
use std::collections::HashMap;
use md5::{self, Digest};
use std::thread;
use std::str::FromStr;
use anyhow::{anyhow, Error, Result};
use etcetera::{choose_app_strategy, choose_base_strategy, AppStrategy, AppStrategyArgs, BaseStrategy};

use clap::{arg, value_parser, Arg, ArgAction, Command};

fn cli() -> Command {
    let cwd = current_dir().unwrap().into_os_string();
    Command::new("hoyoget")
        .about("A tool for downloading and patching hoyoverse games")
        .arg_required_else_help(true)
        .arg(
            Arg::new("game_id")
                .required(true)
        )
        .arg(
            Arg::new("audio")
                .short('a')
                .long("audio")
                .value_delimiter(',')
                .default_value("")
        )
        .arg(
            Arg::new("no-check")
                .short('N')
                .long("no-check")
                .action(ArgAction::SetTrue)
        )
        .arg(
            Arg::new("only-audio")
                .short('A')
                .long("only-audio")
                .action(ArgAction::SetTrue)
        )
        .arg(
            Arg::new("patch")
                .long("patch")
                .short('p')
                .value_parser(clap::value_parser!(PathBuf))
                .require_equals(true)
                .num_args(0..=1)
                .default_missing_value(cwd)
        )
        .arg(
            Arg::new("output-dir")
                .long("output-dir")
                .short('o')
                .value_parser(value_parser!(PathBuf))
        )
        .arg(
            Arg::new("temp-download-dir")
                .long("temp-download-dir")
                .short('t')
                .value_parser(value_parser!(PathBuf))
        )
}

#[derive(Deserialize, Debug)]
struct GamePackagesResult {
    retcode: u8,
    message: String,
    data: GamePackages,
}

#[derive(Deserialize, Debug)]
struct GamePackages {
    game_packages: Vec<GamePackage>,
}

#[derive(Deserialize, Debug)]
struct GamePackage {
    game: GameInfo,
    main: GameMajorAndPatches,
    pre_download: GameMajorAndPatches,
}

#[derive(Deserialize, Debug)]
struct GameInfo {
    id: String,
    biz: String,
}

#[derive(Deserialize, Debug)]
struct GameMajorAndPatches {
    major: Option<GameVersion>,
    patches: Vec<GameVersion>,
}

#[derive(Deserialize, Debug)]
struct GameVersion {
    audio_pkgs: Vec<Piece>,
    game_pkgs: Vec<Piece>,
    res_list_url: String,
    version: String,
}

impl GameVersion {
    fn get_zip_filename(&self) -> Result<&str> {
        Ok(&self
            .game_pkgs
            .first()
            .expect("game_pkgs must have >= 1 element")
            .url
            .rsplit('/')
            .next()
            .expect("zip url must contain a basename")
            .strip_suffix(".001")
            .expect("first zip part should end in .0001")
        )
    }
    fn get_default_dir_name(&self) -> Result<&str> {
        Ok(&self
            .get_zip_filename()?
            .strip_suffix(".zip")
            .expect("zip filename did not end with .zip")
        )
    }
}

#[derive(Deserialize, Debug)]
struct Piece {
    url: String,
    md5: String,
    size: String,
    decompressed_size: String,
    language: Option<String>,
}

impl Piece {
    fn get_filename(&self) -> &str {
        &self.url.rsplit('/').next().unwrap()
    }
    fn get_file_r(&self, base_dir: &PathBuf) -> std::io::Result<File> {
        std::fs::OpenOptions::new()
            .read(true)
            .open(base_dir.join(&self.get_filename()))
    }
    fn get_file_rca(&self, base_dir: &PathBuf) -> std::io::Result<File> {
        std::fs::OpenOptions::new()
            .read(true)
            .create(true)
            .append(true)
            .open(base_dir.join(&self.get_filename()))
    }
    fn get_target_size(&self, client: &reqwest::blocking::Client) -> u64 {
        let response = client.head(&self.url).send().unwrap();
        let length_resp = response
          .headers()
          .get(CONTENT_LENGTH)
          .ok_or_else(|| panic!("response doesn't include the content length")).unwrap();
        u64::from_str(length_resp.to_str().unwrap()).unwrap()
    }
    fn download(&self, f: &mut File, client: &reqwest::blocking::Client, chunk_size: &u64, length: &u64) -> () {
        let filename = &self.get_filename();
        f.seek(std::io::SeekFrom::End(0)).unwrap();
        let mut cursor = f.stream_position().unwrap();
        if cursor == 0 {
            info!(
                target: "zip_part_preflight",
                "Downloading {filename}..." 
            );
        } else if cursor == *length {
            info!(
                target: "zip_part_preflight",
                "{filename} already downloaded ({cursor}={length}), continuing as-is..."
            );
        } else if cursor < *length {            
            info!(
                target: "zip_part_preflight",
                "{filename} partially downloaded ({cursor}<{length}), continuing..."
            );
        } else {
            error!(
                target: "zip_part_preflight",
                "FATAL: existing {filename} somehow larger than expected ({cursor}>{length}), don't know how to proceed.
You can choose to remove the existing file and try again." 
            );
            std::process::exit(-1);
        }
        while cursor < *length {
            let range = HeaderValue::from_str(&format!(
                "bytes={}-{}",
                cursor,
                std::cmp::min(cursor + chunk_size, length- 1))
            ).unwrap();
            let mut resp = client.get(&self.url).header(RANGE, range).send().unwrap();
            std::io::copy(&mut resp, f).unwrap();
            cursor += chunk_size + 1;
        }
    }
    fn check_file(&self, f: File) -> Result<(), Error> {
        let target = self.md5.to_ascii_lowercase();
        let filename = &self.get_filename();
        let mut reader = BufReader::with_capacity(5 * 1_000_000, f);
        reader.seek(std::io::SeekFrom::Start(0)).unwrap();
        let mut context = md5::Context::new();
        loop {
            let part = reader.fill_buf().unwrap();
            if part.is_empty() {
                break;
            }
            context.consume(part);
            let part_len = part.len();
            reader.consume(part_len);
        }
        let digest = context.finalize();
        if format!("{:x}", digest) != target {
            error!(
                target: "checksum",
                "Hash mismatch for {filename}! Expected MD5 digest '{target}' but got '{digest:?}'
Processing the other parts will continue but final .zip extraction won't occur."
            );
            Err(anyhow!("hash mismatch"))
        } else {
            info!(
                target: "checksum",
                "Hash OK for {filename} ({digest:?})"
            );
            Ok(())

        }
    } 
}



fn main() -> Result<(), Error> {
    colog::init();
    let matches = cli().get_matches();

    let game_id: &String = matches.get_one::<String>("game_id").unwrap();
    // TODO
    let patch: Option<&PathBuf> = matches.get_one::<PathBuf>("patch");
    let audios: Vec<&String> = matches.get_many::<String>("audio").unwrap().collect::<Vec<_>>();
    let no_check: bool = matches.get_flag("no-check");
    let only_audio: bool = matches.get_flag("only-audio");

    let strategy = choose_app_strategy(AppStrategyArgs {
        top_level_domain: "me".to_string(),
        author: "emanueljg".to_string(),
        app_name: "hoyoget".to_string(),
    })?;
    let app_data_dir = strategy.data_dir();

    let temp_download_dir = matches.get_one::<PathBuf>("temp-download-dir").unwrap_or(
        &app_data_dir
    );
    create_dir_all(temp_download_dir)?;

    let output_dir = matches.get_one::<PathBuf>("output-dir");

    let client = reqwest::blocking::Client::new();

    let resp = client.get(
        "https://sg-hyp-api.hoyoverse.com/hyp/hyp-connect/api/getGamePackages?launcher_id=VYTpXlbWo8"
    )
    .send()?
    .json::<GamePackagesResult>()?;

    let mut valid_game_ids = Vec::new();
    let mut valid_game_bizs = Vec::new();

    let mut game_packages = Vec::new();
    for pkg in resp.data.game_packages {
        if pkg.game.biz == *game_id || pkg.game.id == *game_id {
            game_packages.push(pkg);
        } else {
            valid_game_ids.push(pkg.game.id);
            if !valid_game_bizs.contains(&pkg.game.biz) {
                valid_game_bizs.push(pkg.game.biz);
            }
        }
    }

    let game_package = match game_packages.len() {
        0 => panic!(
            "game_id {} not found, expected one of ids {:?} or one of bizs {:?}",
            game_id,
            valid_game_ids,
            valid_game_bizs
        ),
        1 => game_packages.first().unwrap(),
        _ => panic!(
            "game_id {} returned a list of multiple when matching on 'biz', use 'id' instead: one of {:?}",
            game_id,
            game_packages.iter().map(|pkg| pkg.game.id.to_owned()).collect::<Vec<_>>()
        ),
    }; 

    let major = game_package.main.major.as_ref().unwrap();

    let audio_packages = audios.iter().map(
        |audio| {
            let mut valid_audios = Vec::new();
            let mut found_audio = None;
            for pkg in &major.audio_pkgs {
                if pkg.language.as_ref().unwrap() == *audio {
                    found_audio = Some(pkg)
                } else {
                    valid_audios.push(pkg.language.clone().unwrap());
                }
            };
            found_audio.unwrap_or_else(|| panic!(
                "audio {} not found, expected one of {:?}", audio, valid_audios
            ))
        }
    ).collect::<Vec<_>>();

    let mut targets = vec![&audio_packages];

    let game_target: Vec<&Piece>;
    if !only_audio {
        game_target = major.game_pkgs.iter().map(|pkg| pkg).collect();
        targets.push(&game_target);
    }

    // CONTENT-LENGTH HEADS
    let mut target_sizes = HashMap::new();
    for target in targets.iter() {
        for piece in target.iter() {
            target_sizes.insert(&piece.url, piece.get_target_size(&client));
        }
    }

    // DOWNLOAD AND CHECKS
    const CHUNK_SIZE: u64 = 10 * 1048576;  // 10 MiB
    thread::scope(|scope| {
        let mut checksum_results = Vec::new();
        for target in targets.into_iter() {
            for piece in target {
                let mut f = piece.get_file_rca(temp_download_dir).unwrap();
                piece.download(&mut f, &client, &CHUNK_SIZE, target_sizes.get(&piece.url).unwrap());
                if !no_check {
                    checksum_results.push(scope.spawn(|| {
                        piece.check_file(f)
                    }));
                }
            }
        }
        for handle in checksum_results {
            if handle.join().unwrap().is_err() {
                error!(
                    target: "checksum",
                    "FATAL: One or more more checksums failed."
                );
                std::process::exit(-1)
            };
        }
    });

    let mut unzip_targets: Vec<Box<dyn Read>> = audio_packages.into_iter()
        .map(|p| Box::new(p.get_file_r(temp_download_dir).unwrap()) as Box<dyn Read>)
        .collect();

    if !only_audio {
        unzip_targets.push(
            Box::new(
            multi_reader::MultiReader::new(
                major.game_pkgs.iter()
                    .map(|p| p.get_file_r(temp_download_dir).unwrap())
            )) as Box<dyn Read>
        );
    }

    for target in unzip_targets {
        let zip = ZipStreamReader::new(
            BufReader::with_capacity(CHUNK_SIZE.try_into()?, target)
        );

        let path = match output_dir {
            Some(path) => path,
            None => &PathBuf::from_str(major.get_default_dir_name()?)?,
        };

        zip.extract(path)?;
    }

    Ok(())
}    

