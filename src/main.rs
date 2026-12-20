//! CLI entry point mirroring `Kohei-Wada/houritsu-builder/src/main.rs`,
//! generalized across Japanese prefectures via `--jurisdiction` (`-j`) and `config/jurisdictions.json`.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

use jp_reiki_builder::archive;
use jp_reiki_builder::build::{self, build};
use jp_reiki_builder::cache::Cache;
use jp_reiki_builder::cleanroom::CleanroomChecker;
use jp_reiki_builder::d1law::D1LawClient;
use jp_reiki_builder::fetch::{self, fetch};
use jp_reiki_builder::jurisdiction::{PublicJurisdiction, Registry};
use jp_reiki_builder::law::DEFAULT_REQUEST_DELAY_SECS;
use jp_reiki_builder::verify::{self, Verdict};

#[derive(Parser)]
#[command(
    name = "jp-reiki-builder",
    about = "Builds Japanese prefectural law repositories as git history from official law databases"
)]
struct Cli {
    /// Override the built-in config/jurisdictions.json with an external JSON file
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Crawl a jurisdiction's official law database into the cache
    Fetch {
        /// Jurisdiction slug (e.g. nagano, hokkaido)
        #[arg(short = 'j', long, env = "REIKI_JURISDICTION")]
        jurisdiction: String,
        /// Cache directory (default: ~/.cache/jp-reiki/<slug>)
        #[arg(long)]
        cache: Option<PathBuf>,
        /// Only this law_type, e.g. Ordinance, Rule, Regulation, Directive, Notice
        #[arg(long)]
        law_type: Option<String>,
        /// Only these clean-room law IDs (repeatable)
        #[arg(long = "law-id")]
        law_ids: Vec<String>,
        /// Stop after this many laws
        #[arg(long)]
        limit: Option<usize>,
        /// Seconds between requests (>= 0.35s for polite crawling)
        #[arg(long, default_value_t = DEFAULT_REQUEST_DELAY_SECS)]
        delay: f64,
        /// Worker count (default 1 for polite crawling against D1-Law)
        #[arg(long, default_value_t = 1)]
        jobs: usize,
        /// Refetch every law, not only those that may have changed
        #[arg(long)]
        full: bool,
    },
    /// Build a jurisdiction's data repository from the cache
    Build {
        /// Jurisdiction slug (e.g. nagano, hokkaido)
        #[arg(short = 'j', long, env = "REIKI_JURISDICTION")]
        jurisdiction: String,
        /// Cache directory (default: ~/.cache/jp-reiki/<slug>)
        #[arg(long)]
        cache: Option<PathBuf>,
        /// Directory for the new repository
        #[arg(long)]
        out: PathBuf,
        /// Only this law_type, e.g. Ordinance
        #[arg(long)]
        law_type: Option<String>,
        /// Skip rumdl
        #[arg(long)]
        no_lint: bool,
    },
    /// Write the cache as one uncompressed stream to stdout, for zstd --long=31
    Pack {
        /// Jurisdiction slug (e.g. nagano, hokkaido)
        #[arg(short = 'j', long, env = "REIKI_JURISDICTION")]
        jurisdiction: String,
        /// Cache directory (default: ~/.cache/jp-reiki/<slug>)
        #[arg(long)]
        cache: Option<PathBuf>,
    },
    /// Restore a cache written by pack from stdin into an empty directory
    Unpack {
        /// Jurisdiction slug (e.g. nagano, hokkaido)
        #[arg(short = 'j', long, env = "REIKI_JURISDICTION")]
        jurisdiction: String,
        /// Cache directory (default: ~/.cache/jp-reiki/<slug>)
        #[arg(long)]
        cache: Option<PathBuf>,
    },
    /// Check a law file of a built checkout against what the official server serves now
    Verify {
        /// Jurisdiction slug (e.g. nagano, hokkaido)
        #[arg(short = 'j', long, env = "REIKI_JURISDICTION")]
        jurisdiction: String,
        /// A law file, or a clean-room law ID to look up in --repo
        target: String,
        /// The data repository checkout to look a law ID up in
        #[arg(long, default_value = ".")]
        repo: PathBuf,
        /// Check this revision from the history of HEAD instead of the file as it is
        #[arg(long)]
        revision: Option<String>,
    },
    /// List configured jurisdictions (optionally filtered to active ones, in text or JSON)
    ListJurisdictions {
        /// Only output jurisdictions with active=true
        #[arg(long)]
        active_only: bool,
        /// Emit JSON array (for CI workflows; omits internal database identifiers)
        #[arg(long)]
        json: bool,
    },
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let registry = Registry::load(cli.config.as_deref())?;
    let cleanroom = CleanroomChecker::from_registry(&registry);

    match cli.command {
        Cmd::Fetch {
            jurisdiction,
            cache,
            law_type,
            law_ids,
            limit,
            delay,
            jobs,
            full,
        } => {
            let j = registry.get(&jurisdiction)?;
            let cache_dir = cache.unwrap_or_else(|| j.default_cache_dir());
            let options = fetch::Options {
                law_type: law_type.as_deref(),
                law_ids,
                limit,
                jobs,
                full,
            };
            let cache = Cache::new(cache_dir);
            let client = D1LawClient::for_jurisdiction(j, delay)?;
            let stats = fetch(j, &client, &cache, &options, &|line| println!("{line}"))?;
            println!("{}", serde_json::to_string(&stats)?);
        }
        Cmd::Build {
            jurisdiction,
            cache,
            out,
            law_type,
            no_lint,
        } => {
            let j = registry.get(&jurisdiction)?;
            let cache_dir = cache.unwrap_or_else(|| j.default_cache_dir());
            let report = build(
                j,
                &cleanroom,
                &Cache::new(cache_dir),
                &out,
                &build::Options {
                    law_type,
                    lint: !no_lint,
                    ..Default::default()
                },
            )?;
            println!("{}", report.to_json(false));
            println!(
                "unknown elements: {}",
                serde_json::to_string(&report.to_json(true)["unknown"])?
            );
        }
        Cmd::Pack {
            jurisdiction,
            cache,
        } => {
            let j = registry.get(&jurisdiction)?;
            let cache_dir = cache.unwrap_or_else(|| j.default_cache_dir());
            let stats = archive::pack(&cache_dir, std::io::stdout().lock())?;
            eprintln!("{}", serde_json::to_string(&stats)?);
        }
        Cmd::Unpack {
            jurisdiction,
            cache,
        } => {
            let j = registry.get(&jurisdiction)?;
            let cache_dir = cache.unwrap_or_else(|| j.default_cache_dir());
            let stats = archive::unpack(std::io::stdin().lock(), &cache_dir)?;
            eprintln!("{}", serde_json::to_string(&stats)?);
        }
        Cmd::Verify {
            jurisdiction,
            target,
            repo,
            revision,
        } => {
            let j = registry.get(&jurisdiction)?;
            let result = verify::locate(&repo, &target, revision.as_deref()).and_then(|local| {
                let client = D1LawClient::for_jurisdiction(j, DEFAULT_REQUEST_DELAY_SECS)?;
                Ok((
                    verify::check(j, &cleanroom, &client, &local, revision.as_deref())?,
                    local,
                ))
            });
            match result {
                Ok((Verdict::Match, local)) => println!("OK {}", local.path),
                Ok((Verdict::Mismatch { reason, diff }, local)) => {
                    println!("MISMATCH {}: {reason}", local.path);
                    if !diff.is_empty() {
                        println!("{diff}");
                    }
                    std::process::exit(1);
                }
                Err(e) => {
                    eprintln!("error: {e:#}");
                    std::process::exit(2);
                }
            }
        }
        Cmd::ListJurisdictions { active_only, json } => {
            let list: Vec<PublicJurisdiction<'_>> = if active_only {
                registry.active().into_iter().map(|j| j.public_view()).collect()
            } else {
                registry.all().iter().map(|j| j.public_view()).collect()
            };
            if json {
                println!("{}", serde_json::to_string_pretty(&list)?);
            } else {
                for item in list {
                    println!(
                        "{}\t{}\t{}\t{}\tactive={}\tfull_weekday={}",
                        item.slug,
                        item.lg_code,
                        item.name_ja,
                        item.repo,
                        item.active,
                        item.full_weekday
                    );
                }
            }
        }
    }
    Ok(())
}
