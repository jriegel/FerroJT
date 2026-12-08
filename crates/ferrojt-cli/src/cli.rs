//! Command line surface: argument parsing, logging setup and the subcommands.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use ferrojt::jt::JtVersion;
use ferrojt::model::Format;
use ferrojt::{Error, Model};
use indicatif::{ProgressBar, ProgressStyle};

/// Read OpenJT files and convert them to glTF / USD.
#[derive(Debug, Parser)]
#[command(
    name = "ferrojt",
    version,
    about,
    long_about = None,
    propagate_version = true
)]
pub struct Cli {
    /// Repeat for more verbose output (-v debug, -vv trace).
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,

    /// Also write logs to this file.
    #[arg(long, global = true, value_name = "FILE")]
    pub log: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Print the format and a summary of a file.
    Info(InfoArgs),
    /// Dump the parsed scene as JSON.
    Inspect(InspectArgs),
    /// Dump a file the way the classic JT tooling reports it.
    Dump(DumpArgs),
    /// Convert a file to another format.
    Convert(ConvertArgs),
    /// Write a file back out as JT, optionally filtered.
    Write(WriteArgs),
    /// Rewrite a JT file smaller: only the geometry the default layer filter
    /// shows and only LOD 0 survive.
    #[command(name = "jt2jt")]
    Jt2Jt(Jt2JtArgs),
    /// List the scene graph.
    Ls(LsArgs),
}

#[derive(Debug, clap::Args)]
pub struct InfoArgs {
    /// File to describe.
    pub input: PathBuf,

    /// Emit machine readable JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, clap::Args)]
pub struct InspectArgs {
    /// File to inspect.
    pub input: PathBuf,

    /// Pretty print the JSON.
    #[arg(short, long)]
    pub pretty: bool,
}

#[derive(Debug, clap::Args)]
pub struct DumpArgs {
    /// Files to dump. Several files are written as a JSON array.
    pub files: Vec<PathBuf>,

    /// Write the JSON to this file instead of standard output.
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Leave the table of contents out of the dump.
    #[arg(long)]
    pub no_toc: bool,

    /// Leave the index arrays of every representation out of the dump.
    #[arg(long)]
    pub no_indices: bool,
}

#[derive(Debug, clap::Args)]
pub struct ConvertArgs {
    /// File to read.
    pub input: PathBuf,

    /// Output file. Defaults to the input name with the target extension.
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Target format. Guessed from the output extension when omitted.
    #[arg(short, long, value_enum)]
    pub format: Option<TargetFormat>,

    /// Revision to write a JT file at: 8.0, 8.1, 9.5 or 10.3. Without this the
    /// newest revision the meshes allow is used, which is 10.3 unless a mesh is
    /// not a closed two-manifold and only the vertex based representation of
    /// JT 8.x can hold it.
    #[arg(long, value_name = "VERSION", value_parser = parse_jt_version)]
    pub jt_version: Option<JtVersion>,

    /// Named layer filter to apply. Without this the filter of the file is
    /// used: the one it declares as active, else the first of the preferred
    /// filter names the file declares (`--prefer-layer-filter`, by default
    /// `FINAL_PART`), else its first declared filter — the state a JT viewer
    /// opens the file with. A file that declares no filter exports every part,
    /// as does `--no-layer-filter`. Only a JT input declares layer filters.
    #[arg(long, value_name = "NAME", conflicts_with = "no_layer_filter")]
    pub layer_filter: Option<String>,

    /// Export every part and ignore the layer filters of the file. Only a JT
    /// input declares layer filters.
    #[arg(long)]
    pub no_layer_filter: bool,

    /// Replace the preferred layer filter list used when the file declares no
    /// active filter: the first name given that the file declares becomes its
    /// default filter. Repeatable, first hit wins; the built-in list holds
    /// `FINAL_PART`.
    #[arg(long, value_name = "NAME")]
    pub prefer_layer_filter: Vec<String>,

    /// Merge everything into one mesh: the transforms of the scene graph are
    /// baked into the coordinates and an instanced part is duplicated at every
    /// placement, so the output holds a single mesh. The colours survive as one
    /// group each; a JT output keeps the first of them, because a JT shape node
    /// holds exactly one material.
    #[arg(long)]
    pub flatten: bool,

    /// Replace the output file if it exists.
    #[arg(short = 'y', long)]
    pub force: bool,
}

#[derive(Debug, clap::Args)]
pub struct LsArgs {
    /// File to walk.
    pub input: PathBuf,

    /// Do not draw a progress bar.
    #[arg(long)]
    pub no_progress: bool,
}

#[derive(Debug, clap::Args)]
pub struct WriteArgs {
    /// File to read.
    pub input: PathBuf,

    /// Output file. Defaults to the input name with `.out.jt` appended.
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Keep every level of detail. Without this only the finest tier of a
    /// range LOD is written, which is what an export uses.
    #[arg(long)]
    pub all_lods: bool,

    /// Named layer filter to apply. Without this the filter of the file is
    /// used: the one it declares as active, else the first of the preferred
    /// filter names the file declares (`--prefer-layer-filter`, by default
    /// `FINAL_PART`), else its first declared filter — which is what `convert`
    /// does as well.
    #[arg(long, value_name = "NAME", conflicts_with = "no_layer_filter")]
    pub layer_filter: Option<String>,

    /// Write every part and ignore the layer filters of the file.
    #[arg(long)]
    pub no_layer_filter: bool,

    /// Replace the preferred layer filter list used when the file declares no
    /// active filter: the first name given that the file declares becomes its
    /// default filter. Repeatable, first hit wins; the built-in list holds
    /// `FINAL_PART`.
    #[arg(long, value_name = "NAME")]
    pub prefer_layer_filter: Vec<String>,

    /// DEFLATE the rebuilt scene graph. On by default — a consumer that is
    /// strict about the specification refuses a scene graph stored raw — and
    /// `--no-compress` keeps the bytes of the source segment as they are.
    #[arg(long, action = clap::ArgAction::Set, default_value_t = true)]
    pub compress: bool,

    /// Rewrite the file at another JT revision: 8.0, 8.1, 9.5 or 10.3. Without
    /// this the file keeps the revision it was read at, which is lossless. Only
    /// revisions of the same family can be exchanged: an 8.x file stores its
    /// triangles in the vertex based representation, a 9.x or 10.x file in the
    /// topologically compressed one, and only the coder of the source revision
    /// is available.
    #[arg(long, value_name = "VERSION", value_parser = parse_jt_version)]
    pub jt_version: Option<JtVersion>,

    /// Merge everything into one mesh instead of rewriting the scene graph: the
    /// transforms of the graph are baked into the coordinates and an instanced
    /// part is duplicated at every placement, so the output holds a single
    /// shape. That is the export writer rather than the rewriter, so the other
    /// segments of the source (PMI, B-rep, meta data) are not carried over,
    /// `--compress` and `--all-lods` do not apply, and only the colour of the
    /// first group survives because a JT shape node holds one material.
    #[arg(long, conflicts_with = "all_lods")]
    pub flatten: bool,

    /// Replace the output file if it exists.
    #[arg(short = 'y', long)]
    pub force: bool,
}

#[derive(Debug, clap::Args)]
pub struct Jt2JtArgs {
    /// JT file to read.
    pub input: PathBuf,

    /// Output file. Defaults to the input name with `.slim.jt` appended.
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Named layer filter to apply. Without this the filter of the file is
    /// used: the one it declares as active, else the first of the preferred
    /// filter names the file declares (`--prefer-layer-filter`, by default
    /// `FINAL_PART`), else its first declared filter — the state a JT viewer
    /// shows. This is the command's whole point: everything the filter hides
    /// is dropped from the output.
    #[arg(long, value_name = "NAME", conflicts_with = "all_layers")]
    pub layer_filter: Option<String>,

    /// Keep every part and ignore the layer filters of the file. The output is
    /// then only pruned of its coarse levels of detail.
    #[arg(long)]
    pub all_layers: bool,

    /// Replace the preferred layer filter list used when the file declares no
    /// active filter: the first name given that the file declares becomes its
    /// default filter. Repeatable, first hit wins; the built-in list holds
    /// `FINAL_PART`.
    #[arg(long, value_name = "NAME")]
    pub prefer_layer_filter: Vec<String>,

    /// Keep every level of detail instead of only LOD 0. Turns off the second
    /// half of what this command shrinks; it exists to compare the result.
    #[arg(long)]
    pub all_lods: bool,

    /// DEFLATE the rebuilt scene graph. On by default — a consumer that is
    /// strict about the specification refuses a scene graph stored raw.
    #[arg(long, action = clap::ArgAction::Set, default_value_t = true)]
    pub compress: bool,

    /// Rewrite the file at another JT revision: 8.0, 8.1, 9.5 or 10.3. Without
    /// this the file keeps the revision it was read at. Only revisions of the
    /// same representation family can be exchanged, and a revision change
    /// re-encodes every shape, which a mesh that is not a closed two-manifold
    /// does not survive.
    #[arg(long, value_name = "VERSION", value_parser = parse_jt_version)]
    pub jt_version: Option<JtVersion>,

    /// Keep the data segments no node references: the `XT B-Rep`,
    /// `MultiXT B-Rep`, `STT` and wireframe payloads a CAD system attaches for
    /// its own re-import. They are dropped by default — nothing in a viewer
    /// reads them and they often outweigh the tessellation — and this flag is
    /// the escape hatch for a consumer that wants the solid model back.
    #[arg(long)]
    pub keep_data_segments: bool,

    /// Replace the output file if it exists.
    #[arg(short = 'y', long)]
    pub force: bool,
}

/// Parse a JT revision for `--jt-version`.
fn parse_jt_version(text: &str) -> Result<JtVersion, String> {
    text.parse::<JtVersion>().map_err(|err| err.to_string())
}

/// Formats `ferrojt` can write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum TargetFormat {
    /// OpenJT (JT) package.
    Jt,
    /// glTF 2.0 binary container.
    Glb,
    /// glTF 2.0 JSON with a data URI buffer.
    Gltf,
    /// Universal Scene Description, ASCII `.usda`.
    Usd,
}

impl From<TargetFormat> for Format {
    fn from(format: TargetFormat) -> Self {
        match format {
            TargetFormat::Jt => Format::Jt,
            TargetFormat::Glb => Format::Glb,
            TargetFormat::Gltf => Format::Gltf,
            TargetFormat::Usd => Format::Usd,
        }
    }
}

/// Install a `tracing` subscriber driven by `-v` / `--log`.
pub fn init_tracing(verbose: u8, log: Option<&Path>) -> Result<()> {
    let level = match verbose {
        0 => "info",
        1 => "debug",
        _ => "trace",
    };
    let filter = std::env::var("FERROJT_LOG").unwrap_or_else(|_| format!("ferrojt={level},warn"));
    let filter = tracing_subscriber::EnvFilter::try_new(filter)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));

    let registry = tracing_subscriber::fmt().with_env_filter(filter);
    match log {
        Some(path) => {
            let file = std::fs::File::create(path)
                .with_context(|| format!("creating log file {}", path.display()))?;
            registry.with_writer(file).with_ansi(false).init();
        }
        None => registry.with_writer(std::io::stderr).init(),
    }
    Ok(())
}

pub fn info(args: &InfoArgs) -> Result<()> {
    let format = Format::detect(&args.input);
    let summary = serde_json::json!({
        "path": args.input.display().to_string(),
        "format": format.to_string(),
        "readable": format.is_readable(),
        "writable": format.is_writable(),
    });
    if args.json {
        println!("{}", serde_json::to_string_pretty(&summary)?);
    } else {
        println!("{}  [{}]", args.input.display(), format);
        println!("  readable: {}", format.is_readable());
        println!("  writable: {}", format.is_writable());
    }
    // Reading still needs a JT implementation; report it as a clean message.
    match ferrojt::open(&args.input) {
        Ok(model) => print_summary(&args.input, &model, args.json)?,
        Err(err) => report_not_implemented(&err)?,
    }
    Ok(())
}

pub fn inspect(args: &InspectArgs) -> Result<()> {
    let model = load(&args.input)?;
    let value = serde_json::to_value(&model)?;
    let text = if args.pretty {
        serde_json::to_string_pretty(&value)?
    } else {
        serde_json::to_string(&value)?
    };
    println!("{text}");
    Ok(())
}

/// Dump files the way the classic JT tooling reports them.
///
/// Several files are written as a JSON array with the members of each object
/// indented one level deeper, which is what the reference tool does.
pub fn dump(args: &DumpArgs) -> Result<()> {
    if args.files.is_empty() {
        bail!("no input JT files given");
    }
    let mut config = ferrojt::jt::DUMP_ALL;
    if args.no_toc {
        config &= !ferrojt::jt::DUMP_TOC;
    }
    if args.no_indices {
        config &= !ferrojt::jt::DUMP_MESH;
    }

    let multiple = args.files.len() > 1;
    let indent = i32::from(multiple) + 1;

    let mut text = String::new();
    if multiple {
        text.push_str("[\n");
    }
    for (position, path) in args.files.iter().enumerate() {
        if position != 0 {
            text.push(',');
        }
        let file = ferrojt::jt::JtFile::open(path)
            .map_err(|err| map_error(path, err))
            .with_context(|| format!("reading {}", path.display()))?;
        text.push_str(&ferrojt::jt::dump(&file, config, indent)?);
    }
    if multiple {
        text.push_str("]\n");
    }

    match &args.output {
        Some(path) => {
            std::fs::write(path, &text).with_context(|| format!("writing {}", path.display()))?;
        }
        None => print!("{text}"),
    }
    Ok(())
}

pub fn convert(args: &ConvertArgs) -> Result<()> {
    let format = match args.format {
        Some(format) => format.into(),
        None => args.output.as_ref().map_or(Format::Glb, Format::detect),
    };
    // A JT file without an explicit name would land on its own input, so the
    // rewrite gets a name of its own as `write` does.
    let output = args.output.clone().unwrap_or_else(|| {
        if format == Format::Jt {
            default_jt_output(&args.input)
        } else {
            default_output(&args.input, args.format)
        }
    });
    if !Format::detect(&args.input).is_readable() {
        bail!("{} cannot be read by ferrojt", args.input.display());
    }
    if !format.is_writable() {
        bail!("{format} cannot be written by ferrojt");
    }
    if output.exists() && !args.force {
        bail!("{} exists; pass --force to overwrite", output.display());
    }

    // The layer filters are a JT feature and only the JT reader knows the level
    // of detail of a representation, so a JT input goes through that reader;
    // every other input arrives as a neutral model. The filter that ended up
    // deciding is reported below.
    let mut applied_filter: Option<String> = None;
    let model = if Format::detect(&args.input) == Format::Jt {
        // A transfer only draws the finest tier of the parts the filter keeps,
        // so read the file lazily and let `jt_model` pull in just those
        // segments instead of parsing every coarse tier, B-rep and PMI block.
        let mut file = ferrojt::jt::JtFile::open_lazy(&args.input)
            .map_err(|err| map_error(&args.input, err))
            .with_context(|| format!("loading {}", args.input.display()))?;
        let (model, applied) = jt_model(
            &mut file,
            args.layer_filter.as_deref(),
            args.no_layer_filter,
            &args.prefer_layer_filter,
        )?;
        applied_filter = applied;
        model
    } else {
        if args.layer_filter.is_some() || args.no_layer_filter {
            bail!(
                "only a JT input declares layer filters, {} does not",
                args.input.display()
            );
        }
        load(&args.input)?
    };

    // Flattening is a transform of the model rather than an option of a writer:
    // what follows is an ordinary scene graph with one node and one mesh.
    let model = if args.flatten {
        model.flattened()
    } else {
        model
    };

    let bar = spinner(&format.to_string());
    if format == Format::Jt {
        ferrojt::jt::model_to_file(&model, &output, args.jt_version)
            .map_err(|err| anyhow::anyhow!("{err}"))
            .with_context(|| format!("writing {}", output.display()))?;
    } else {
        ferrojt::export::write_to_file(format, &model, &output)
            .map_err(|err| anyhow::anyhow!("{err}"))
            .with_context(|| format!("writing {}", output.display()))?;
    }
    finish(bar);

    println!(
        "{} -> {} [{}]",
        args.input.display(),
        output.display(),
        if format == Format::Jt {
            jt_version_text(&output)?
        } else {
            format.to_string()
        }
    );
    if let Some(name) = applied_filter.as_deref() {
        let note = if args.layer_filter.is_some() {
            ""
        } else {
            " (the default of the file)"
        };
        println!("    layer filter: {name}{note}");
    }
    if args.flatten {
        println!(
            "    merged into {} mesh with {} triangles and {} material{}",
            model.meshes.len(),
            model.triangle_count(),
            model.materials.len(),
            if model.materials.len() == 1 { "" } else { "s" }
        );
    }
    Ok(())
}

/// The model of a JT input and the layer filter that decided it.
///
/// An explicit `name` wins. Without one the filter is the one an interactive
/// viewer opens the file with: the filter named by `ACTIVELAYERFILTER::` when
/// the file declares it, else the first of `preferred` that the file declares
/// (the built-in preference list when the flag was not given), else its first
/// declared filter — the state the JT viewers of the CAD world land on, so a
/// conversion without arguments exports what those viewers show. A file that
/// declares no filter at all keeps every part, and so does `no_filter`.
///
/// The call also prepares a lazily opened file: it reads the key/value streams
/// the filter table lives in, then the representations the walk below draws.
/// An eagerly opened file changes nothing here, so the same code serves both.
fn jt_model(
    file: &mut ferrojt::jt::JtFile,
    name: Option<&str>,
    no_filter: bool,
    preferred: &[String],
) -> ferrojt::Result<(Model, Option<String>)> {
    if no_filter {
        file.prepare_transfer(None, false);
        return Ok((file.to_model_unfiltered(), None));
    }
    // The name of the filter a file defaults to sits in its key/value streams,
    // which a lazily opened file has not read yet.
    file.prepare_layers();
    let Some(name) = name
        .map(str::to_owned)
        .or_else(|| default_filter_of(file, preferred))
    else {
        file.prepare_transfer(None, false);
        return Ok((file.to_model(), None));
    };
    let filter = file.layer_filter(Some(&name))?;
    file.prepare_transfer(filter.as_ref(), false);
    Ok((file.to_model_with_filter(&name)?, Some(name)))
}

/// The default layer filter of a file under the preference list of a command:
/// the list it was given, or the built-in one when the flag was not.
fn default_filter_of(file: &ferrojt::jt::JtFile, preferred: &[String]) -> Option<String> {
    if preferred.is_empty() {
        file.default_layer_filter()
    } else {
        let names: Vec<&str> = preferred.iter().map(String::as_str).collect();
        file.default_layer_filter_with(&names)
    }
}

/// The revision a written JT file ended up at.
fn jt_version_text(path: &Path) -> Result<String> {
    Ok(ferrojt::jt::read_header(path)?.version_text())
}

/// Write a JT file back out, dropping what the filters reject.
pub fn write(args: &WriteArgs) -> Result<()> {
    let file = jt_file(&args.input)?;
    let output = args
        .output
        .clone()
        .unwrap_or_else(|| default_jt_output(&args.input));
    if output.exists() && !args.force {
        bail!("{} exists; pass --force to overwrite", output.display());
    }

    // Same default as `convert`: the filter the file points at itself, so a
    // rewrite without arguments keeps what a JT viewer shows.
    let applied_filter = if args.no_layer_filter {
        None
    } else {
        args.layer_filter
            .clone()
            .or_else(|| default_filter_of(&file, &args.prefer_layer_filter))
    };
    let options = ferrojt::jt::WriteOptions {
        all_lods: args.all_lods,
        no_layer_filter: args.no_layer_filter,
        layer_filter: applied_filter.clone(),
        drop_unreferenced_segments: false,
        compress: args.compress,
        version: args.jt_version,
    };
    let bar = spinner("JT");
    if args.flatten {
        // The merged mesh has no scene graph to re-serialise, so this is the
        // export writer: the model of the file, merged, written from scratch.
        let model = if let Some(name) = applied_filter.as_deref() {
            file.to_model_with_filter(name)
                .map_err(|err| map_error(&args.input, err))?
        } else {
            file.to_model_unfiltered()
        };
        let model = model.flattened();
        ferrojt::jt::model_to_file(&model, &output, args.jt_version)
            .map_err(|err| map_error(&args.input, err))
            .with_context(|| format!("writing {}", output.display()))?;
    } else {
        ferrojt::jt::write_to_file(&file, &output, &options)
            .map_err(|err| map_error(&args.input, err))
            .with_context(|| format!("writing {}", output.display()))?;
    }
    finish(bar);

    let written = ferrojt::jt::JtFile::open(&output)
        .map_err(|err| map_error(&output, err))
        .with_context(|| format!("reading {} back", output.display()))?;
    let before = summarize(&file)?;
    let after = summarize(&written)?;
    println!(
        "{} -> {} [JT {}]  {} nodes, {} representations, {} segments",
        args.input.display(),
        output.display(),
        written.header.version_text(),
        after.0,
        after.1,
        written.toc.len()
    );
    if let Some(name) = applied_filter.as_deref() {
        let note = if args.layer_filter.is_some() {
            ""
        } else {
            " (the default of the file)"
        };
        println!("    layer filter: {name}{note}");
    }
    if !args.flatten && before != after {
        println!(
            "  filtered: {} nodes and {} representations dropped",
            before.0.saturating_sub(after.0),
            before.1.saturating_sub(after.1)
        );
    }
    if args.flatten {
        println!(
            "    merged into one shape from {} representations",
            before.1
        );
    }
    Ok(())
}

/// Shrink a JT file: the geometry the default layer filter hides never reaches
/// the output, and only the finest level of detail (LOD 0) is kept. Both halves
/// together are what makes the written file way smaller than its source.
pub fn jt2jt(args: &Jt2JtArgs) -> Result<()> {
    let file = jt_file(&args.input)?;
    let output = args
        .output
        .clone()
        .unwrap_or_else(|| slim_jt_output(&args.input));
    if output.exists() && !args.force {
        bail!("{} exists; pass --force to overwrite", output.display());
    }

    // The same rule `convert`, `write` and the viewer open a file with: the
    // filter the file points at itself (active, else the first preferred name
    // it declares, else the first declared one). `--all-layers` opts out and
    // keeps every part.
    let applied_filter = if args.all_layers {
        None
    } else {
        args.layer_filter
            .clone()
            .or_else(|| default_filter_of(&file, &args.prefer_layer_filter))
    };
    let options = ferrojt::jt::WriteOptions {
        all_lods: args.all_lods,
        no_layer_filter: args.all_layers,
        layer_filter: applied_filter.clone(),
        drop_unreferenced_segments: !args.keep_data_segments,
        compress: args.compress,
        version: args.jt_version,
    };
    let bar = spinner("JT");
    ferrojt::jt::write_to_file(&file, &output, &options)
        .map_err(|err| map_error(&args.input, err))
        .with_context(|| format!("writing {}", output.display()))?;
    finish(bar);

    let source_bytes = std::fs::metadata(&args.input)
        .with_context(|| format!("reading {}", args.input.display()))?
        .len();
    let written = ferrojt::jt::JtFile::open(&output)
        .map_err(|err| map_error(&output, err))
        .with_context(|| format!("reading {} back", output.display()))?;
    let before = summarize(&file)?;
    let after = summarize(&written)?;
    let out_bytes = std::fs::metadata(&output)
        .with_context(|| format!("reading {}", output.display()))?
        .len();
    println!(
        "{} -> {} [JT {}]  {} nodes, {} representations, {} segments",
        args.input.display(),
        output.display(),
        written.header.version_text(),
        after.0,
        after.1,
        written.toc.len()
    );
    if let Some(name) = applied_filter.as_deref() {
        let note = if args.layer_filter.is_some() {
            ""
        } else {
            " (the default of the file)"
        };
        println!("    layer filter: {name}{note}");
    } else {
        println!("    layer filter: none (every layer kept)");
    }
    if args.all_lods {
        println!("    levels of detail: all kept");
    } else {
        println!("    levels of detail: only LOD 0 kept");
    }
    if !args.keep_data_segments {
        let dropped = file
            .toc
            .iter()
            .filter(|entry| {
                !matches!(entry.kind, 1 | 31)
                    && !(6..=16).contains(&entry.kind)
                    && !written.toc.iter().any(|kept| kept.guid == entry.guid)
            })
            .count();
        if dropped != 0 {
            println!("    data segments: {dropped} unreferenced segments dropped");
        }
    }
    if before != after {
        println!(
            "  filtered: {} nodes and {} representations dropped",
            before.0.saturating_sub(after.0),
            before.1.saturating_sub(after.1)
        );
    }
    let share = if source_bytes == 0 {
        0.0
    } else {
        100.0 * out_bytes as f64 / source_bytes as f64
    };
    println!(
        "    {} bytes -> {} bytes ({share:.1} % of the source)",
        source_bytes, out_bytes
    );
    Ok(())
}

/// Nodes and representations a loaded file holds.
fn summarize(file: &ferrojt::jt::JtFile) -> Result<(usize, usize)> {
    let graph = file
        .lsg
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("the file has no logical scene graph"))?;
    let representations = graph
        .loaded
        .iter()
        .filter(|stored| stored.element.geometry().is_some())
        .count();
    Ok((graph.nodes.len(), representations))
}

pub fn ls(args: &LsArgs) -> Result<()> {
    let model = load(&args.input)?;
    let bar = if args.no_progress {
        ProgressBar::hidden()
    } else {
        ProgressBar::new(model.nodes.len() as u64).with_style(
            ProgressStyle::with_template("{wide_bar} {pos}/{len} nodes")
                .expect("valid progress template"),
        )
    };
    for scene in &model.scenes {
        println!("scene {}", scene.name.as_deref().unwrap_or("(default)"));
        for root in &scene.roots {
            print_node(&model, *root, 1, &bar);
        }
    }
    bar.finish_and_clear();
    println!(
        "\n{} nodes, {} meshes, {} materials, {} triangles",
        model.nodes.len(),
        model.meshes.len(),
        model.materials.len(),
        model.triangle_count()
    );
    Ok(())
}

fn print_node(model: &Model, index: usize, depth: usize, bar: &ProgressBar) {
    let Some(node) = model.nodes.get(index) else {
        eprintln!("{}node #{index} is missing", "  ".repeat(depth));
        return;
    };
    let indent = "  ".repeat(depth);
    let name = node.name.as_deref().unwrap_or("(unnamed)");
    let meshes = node.instances.len();
    println!("{indent}{name}  [{:?}]  meshes={meshes}", node.kind);
    bar.inc(1);
    for child in &node.children {
        print_node(model, *child, depth + 1, bar);
    }
}

fn load(path: &Path) -> Result<Model> {
    ferrojt::open(path)
        .map_err(|err| map_error(path, err))
        .with_context(|| format!("loading {}", path.display()))
}

/// Read a JT file without turning it into a model yet.
fn jt_file(path: &Path) -> Result<ferrojt::jt::JtFile> {
    ferrojt::jt::JtFile::open(path)
        .map_err(|err| map_error(path, err))
        .with_context(|| format!("loading {}", path.display()))
}

/// Turn the library's errors into friendly CLI messages.
fn map_error(path: &Path, err: Error) -> anyhow::Error {
    match err {
        Error::NotImplemented(what) => anyhow::anyhow!(
            "{what} is not implemented yet, so {} cannot be read. \
             The reader lands in `crates/ferrojt/src/jt`.",
            path.display()
        ),
        other => anyhow::Error::new(other).context(format!("reading {}", path.display())),
    }
}

/// Print the not-implemented note without failing the command.
fn report_not_implemented(err: &Error) -> Result<()> {
    match err {
        Error::NotImplemented(what) => {
            println!("  note: {what} is not implemented yet");
            Ok(())
        }
        other => Err(anyhow::anyhow!("{other}")),
    }
}

fn print_summary(path: &Path, model: &Model, json: bool) -> Result<()> {
    let summary = serde_json::json!({
        "nodes": model.nodes.len(),
        "meshes": model.meshes.len(),
        "materials": model.materials.len(),
        "textures": model.textures.len(),
        "vertices": model.vertex_count(),
        "triangles": model.triangle_count(),
        "unit": model.unit,
        "up_axis": model.up_axis,
        "bounds": model.bounds,
    });
    if json {
        let mut value = serde_json::json!({ "path": path.display().to_string() });
        if let (Some(object), Some(extra)) = (value.as_object_mut(), summary.as_object()) {
            object.extend(extra.clone());
        }
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        println!("  nodes:     {}", model.nodes.len());
        println!("  meshes:    {}", model.meshes.len());
        println!("  materials: {}", model.materials.len());
        println!("  triangles: {}", model.triangle_count());
    }
    Ok(())
}

fn default_output(input: &Path, format: Option<TargetFormat>) -> PathBuf {
    let format = format.map(Format::from).unwrap_or(Format::Glb);
    // `with_extension` cannot be used: the sample files carry a dot in their
    // stem (`example_block_jt9.5.jt`), which it would truncate at.
    let stem = input.file_stem().unwrap_or_default().to_string_lossy();
    input.with_file_name(format!("{stem}.{}", format.extension()))
}

/// Default name for a rewritten JT file.
///
/// `with_extension` cannot be used here: the sample files carry a dot in their
/// stem (`example_block_jt9.5.jt`), which it would truncate at.
fn default_jt_output(input: &Path) -> PathBuf {
    let stem = input.file_stem().unwrap_or_default().to_string_lossy();
    input.with_file_name(format!("{stem}.out.jt"))
}

/// `<stem>.slim.jt` beside the input: the default output name of `jt2jt`.
fn slim_jt_output(input: &Path) -> PathBuf {
    let stem = input.file_stem().unwrap_or_default().to_string_lossy();
    input.with_file_name(format!("{stem}.slim.jt"))
}

fn spinner(label: &str) -> ProgressBar {
    let bar = ProgressBar::new_spinner().with_message(label.to_string());
    bar.enable_steady_tick(std::time::Duration::from_millis(100));
    bar
}

fn finish(bar: ProgressBar) {
    bar.finish_and_clear();
    let _ = std::io::stdout().flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn target_format_maps_to_model_format() {
        assert_eq!(Format::from(TargetFormat::Jt), Format::Jt);
        assert_eq!(Format::from(TargetFormat::Glb), Format::Glb);
        assert_eq!(Format::from(TargetFormat::Gltf), Format::Gltf);
        assert_eq!(Format::from(TargetFormat::Usd), Format::Usd);
    }

    #[test]
    fn default_output_uses_target_extension() {
        let path = Path::new("gear.jt");
        assert_eq!(
            default_output(path, Some(TargetFormat::Glb)),
            PathBuf::from("gear.glb")
        );
        assert_eq!(
            default_output(path, Some(TargetFormat::Usd)),
            PathBuf::from("gear.usda")
        );
        // A dot inside the stem survives: the sample files are named that way.
        assert_eq!(
            default_output(Path::new("example_block_jt9.5.jt"), Some(TargetFormat::Glb)),
            PathBuf::from("example_block_jt9.5.glb")
        );
    }

    fn parse_dump(args: &[&str]) -> DumpArgs {
        match Cli::try_parse_from(args).expect("valid arguments").command {
            Command::Dump(args) => args,
            other => panic!("expected the dump subcommand, got {other:?}"),
        }
    }

    #[test]
    fn dump_arguments_mirror_the_reference_tool() {
        let args = parse_dump(&["ferrojt", "dump", "one.jt"]);
        assert_eq!(args.files, [PathBuf::from("one.jt")]);
        assert_eq!(args.output, None);

        let args = parse_dump(&["ferrojt", "dump", "one.jt", "two.jt", "-o", "out.json"]);
        assert_eq!(args.files.len(), 2);
        assert_eq!(args.output, Some(PathBuf::from("out.json")));

        let args = parse_dump(&["ferrojt", "dump", "one.jt", "--no-toc", "--no-indices"]);
        assert!(args.no_toc);
        assert!(args.no_indices);
    }

    fn parse_convert(args: &[&str]) -> ConvertArgs {
        match Cli::try_parse_from(args).expect("valid arguments").command {
            Command::Convert(args) => args,
            other => panic!("expected the convert subcommand, got {other:?}"),
        }
    }

    #[test]
    fn convert_arguments_carry_the_layer_filter() {
        let args = parse_convert(&["ferrojt", "convert", "gear.jt"]);
        assert_eq!(args.layer_filter, None);
        assert!(!args.no_layer_filter);
        assert_eq!(args.jt_version, None);
        assert_eq!(args.format, None);

        let args = parse_convert(&["ferrojt", "convert", "gear.glb", "-f", "jt"]);
        assert_eq!(args.format, Some(TargetFormat::Jt));

        let args = parse_convert(&["ferrojt", "convert", "gear.jt", "--jt-version", "8.1"]);
        assert_eq!(args.jt_version, Some(JtVersion::V8_1));

        let args = parse_convert(&["ferrojt", "convert", "gear.jt", "--layer-filter", "LAYCUR"]);
        assert_eq!(args.layer_filter.as_deref(), Some("LAYCUR"));
        assert!(!args.no_layer_filter);

        let args = parse_convert(&["ferrojt", "convert", "gear.jt", "--no-layer-filter"]);
        assert_eq!(args.layer_filter, None);
        assert!(args.no_layer_filter);
    }

    #[test]
    fn the_preference_list_is_a_repeatable_flag() {
        let args = parse_convert(&["ferrojt", "convert", "gear.jt"]);
        assert!(
            args.prefer_layer_filter.is_empty(),
            "no flag: the built-in list applies"
        );

        let args = parse_convert(&[
            "ferrojt",
            "convert",
            "gear.jt",
            "--prefer-layer-filter",
            "SHELL",
            "--prefer-layer-filter=FINAL_PART",
        ]);
        assert_eq!(args.prefer_layer_filter, ["SHELL", "FINAL_PART"]);
    }

    #[test]
    fn a_named_filter_and_no_filter_cannot_be_combined() {
        let error = Cli::try_parse_from([
            "ferrojt",
            "convert",
            "gear.jt",
            "--layer-filter",
            "ALL",
            "--no-layer-filter",
        ])
        .expect_err("the two filters conflict");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::ArgumentConflict,
            "{error}"
        );
    }

    /// Without an argument a conversion applies the filter the file points at
    /// itself — the state a JT viewer opens the file with — and says so.
    #[test]
    fn the_default_layer_filter_is_the_one_of_the_file() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("the workspace root")
            .join("data")
            .join("ExampleFiles");

        // The NX sample declares LAYCUR (LAYERFILTER000, its current layer)
        // and ALL (LAYERFILTER001), and leaves ACTIVELAYERFILTER:: empty, so
        // the first declared filter — LAYCUR — decides.
        let mut block = sample(&root, "example_block_jt9.5.jt");
        let (model, applied) =
            jt_model(&mut block, None, false, &[]).expect("the default resolves");
        assert_eq!(applied.as_deref(), Some("LAYCUR"));
        assert_eq!(
            model.meshes.len(),
            block.to_model_unfiltered().meshes.len(),
            "LAYCUR covers the layer the sample tags"
        );

        // A name on the command line wins, and an undeclared name is refused.
        let (_, applied) =
            jt_model(&mut block, Some("LAYCUR"), false, &[]).expect("LAYCUR is declared");
        assert_eq!(applied.as_deref(), Some("LAYCUR"));
        let error =
            jt_model(&mut block, Some("NOPE"), false, &[]).expect_err("NOPE is not declared");
        assert!(error.to_string().contains("ALL"), "{error}");

        let (_, applied) = jt_model(&mut block, None, true, &[]).expect("unfiltered");
        assert_eq!(applied, None, "--no-layer-filter applies nothing");

        // A preference list picks a named filter even when the file leaves
        // the active filter unset; a preferred name the file does not declare
        // changes nothing, and the preference list never applies to a file
        // without any filter declaration at all.
        let (model, applied) =
            jt_model(&mut block, None, false, &["ALL".to_string()]).expect("ALL is declared");
        assert_eq!(applied.as_deref(), Some("ALL"));
        assert_eq!(model.meshes.len(), 1);
        let (_, applied) = jt_model(&mut block, None, false, &["NOPE".to_string()])
            .expect("an undeclared preference is skipped");
        assert_eq!(applied.as_deref(), Some("LAYCUR"));
        let mut plain = sample(&root, "example_block_jt8.1.jt");
        let (model, applied) =
            jt_model(&mut plain, None, false, &["ALL".to_string()]).expect("the default resolves");
        assert_eq!(applied, None);
        assert_eq!(model.meshes.len(), 1);
    }

    /// Opens a sample of the repository for a test.
    fn sample(root: &Path, name: &str) -> ferrojt::jt::JtFile {
        ferrojt::jt::JtFile::open(root.join(name)).expect("the sample opens")
    }

    /// Several files become one JSON array, which is what the reference tool
    /// writes and what the tests compare against.
    ///
    /// Only samples that have a reference dump are used. `SampleJT_Server.jt`
    /// has a `Shape_Vertex` child under an `Instance`, and the reference writer
    /// has no branch for that node type: it emits the separator comma and then
    /// nothing at all, which leaves a dangling comma in its own output. The
    /// Rust writer reproduces that byte for byte, so the sample cannot be
    /// parsed as JSON and is left to the byte-for-byte comparison in
    /// `crates/ferrojt/tests/dump.rs`.
    #[test]
    fn dumping_several_files_produces_a_json_array() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("the workspace root")
            .join("data")
            .join("ExampleFiles");
        let reference = root.parent().expect("data directory").join("Reference");
        let has_reference = |path: &Path| {
            let stem = path.file_stem().expect("stem").to_string_lossy();
            reference.join(format!("{stem}.json")).is_file()
        };
        let mut files = std::fs::read_dir(&root)
            .expect("sample directory")
            .map(|entry| entry.expect("entry").path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "jt") && has_reference(path))
            .collect::<Vec<_>>();
        files.sort();
        files.truncate(2);
        if files.len() < 2 {
            return;
        }

        let directory = std::env::temp_dir().join("ferrojt-cli-dump-test");
        std::fs::create_dir_all(&directory).expect("temporary directory");
        let output = directory.join("array.json");
        let args = DumpArgs {
            files,
            output: Some(output.clone()),
            no_toc: false,
            no_indices: false,
        };
        dump(&args).expect("dumping the samples");

        let text = std::fs::read_to_string(&output).expect("dump output");
        let value: serde_json::Value = serde_json::from_str(&text).expect("the dump is JSON");
        assert_eq!(value.as_array().map(Vec::len), Some(2));
        let _ = std::fs::remove_dir_all(&directory);
    }

    fn parse_jt2jt(args: &[&str]) -> Jt2JtArgs {
        match Cli::try_parse_from(args).expect("valid arguments").command {
            Command::Jt2Jt(args) => args,
            other => panic!("expected the jt2jt subcommand, got {other:?}"),
        }
    }

    #[test]
    fn jt2jt_arguments_default_to_the_slimming_form() {
        let args = parse_jt2jt(&["ferrojt", "jt2jt", "gear.jt"]);
        assert_eq!(args.input, PathBuf::from("gear.jt"));
        assert_eq!(args.output, None);
        assert_eq!(args.layer_filter, None);
        assert!(
            !args.all_layers,
            "the filter of the file applies by default"
        );
        assert!(!args.all_lods, "only LOD 0 is written by default");
        assert!(args.compress);
        assert_eq!(args.jt_version, None);
        assert!(
            !args.keep_data_segments,
            "segments no node references are dropped by default"
        );
        assert!(!args.force);

        let args = parse_jt2jt(&[
            "ferrojt",
            "jt2jt",
            "gear.jt",
            "--all-layers",
            "--all-lods",
            "--keep-data-segments",
        ]);
        assert!(args.all_layers && args.all_lods && args.keep_data_segments);

        let args = parse_jt2jt(&[
            "ferrojt",
            "jt2jt",
            "gear.jt",
            "--layer-filter",
            "FINAL_PART",
        ]);
        assert_eq!(args.layer_filter.as_deref(), Some("FINAL_PART"));

        let error = Cli::try_parse_from([
            "ferrojt",
            "jt2jt",
            "gear.jt",
            "--layer-filter",
            "ALL",
            "--all-layers",
        ])
        .expect_err("a named filter and --all-layers conflict");
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::ArgumentConflict,
            "{error}"
        );
    }

    #[test]
    fn the_slim_output_name_keeps_a_multi_dot_stem() {
        assert_eq!(
            slim_jt_output(Path::new("part.jt")),
            PathBuf::from("part.slim.jt")
        );
        assert_eq!(
            slim_jt_output(Path::new("example_block_jt9.5.jt")),
            PathBuf::from("example_block_jt9.5.slim.jt")
        );
    }

    #[test]
    fn a_slim_rewrite_shrinks_a_file_and_refuses_to_overwrite() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("the workspace root")
            .join("data")
            .join("ExampleFiles");
        let input = root.join("example_block_jt10.3.jt");
        let directory =
            std::env::temp_dir().join(format!("ferrojt-cli-jt2jt-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("temporary directory");
        let output = directory.join("block.slim.jt");
        let source = std::fs::read(&input).expect("sample");

        let args = Jt2JtArgs {
            input: input.clone(),
            output: Some(output.clone()),
            layer_filter: None,
            all_layers: false,
            prefer_layer_filter: Vec::new(),
            all_lods: false,
            compress: true,
            jt_version: None,
            keep_data_segments: false,
            force: false,
        };
        jt2jt(&args).expect("the slim rewrite");
        let slim = std::fs::read(&output).expect("slim output");
        assert!(
            slim.len() < source.len(),
            "the slim file has to be smaller: {} against {} bytes",
            slim.len(),
            source.len()
        );
        assert!(
            ferrojt::jt::JtFile::open(&output).is_ok(),
            "the slim file reads back"
        );

        jt2jt(&args).expect_err("an existing output is refused without --force");
        let args = Jt2JtArgs {
            force: true,
            ..args
        };
        jt2jt(&args).expect("--force overwrites");
        let _ = std::fs::remove_dir_all(&directory);
    }
}
