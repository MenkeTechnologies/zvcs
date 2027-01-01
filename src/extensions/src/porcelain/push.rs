use anyhow::{anyhow, bail, Result};
use std::process::ExitCode;

use gix::bstr::ByteSlice;
use gix::hash::ObjectId;
use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};
use gix::refs::Target;
use gix::remote::Direction;

use super::push_proto::{self, Request};

/// `git push`'s usage block, byte-for-byte from stock git 2.55.0. `parse-options`
/// answers `-h` with it on stdout and exits 0, before any repository setup.
/// `cmd_push()`'s `struct option options[]` (builtin/push.c), in table order, as
/// [`super::resolve_long_aliased`] reads it. `-4`/`--ipv4` and `-6`/`--ipv6`
/// come from `OPT_IPVERSION`, which is `PARSE_OPT_NONEG`.
const LONG_OPTS: &[super::LongOpt] = &[
    super::LongOpt { name: "verbose",                     neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "quiet",                       neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "repo",                        neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "all",                         neg: true,  arg: super::Arg::None },
    // `OPT_ALIAS(0, "branches", "all")`: `preprocess_options()` copies the source
    // entry over the alias, keeping only the alias's own name.
    super::LongOpt { name: "branches",                    neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "mirror",                      neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "delete",                      neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "tags",                        neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "dry-run",                     neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "porcelain",                   neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "force",                       neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "force-with-lease",            neg: true,  arg: super::Arg::Optional },
    // `OPT_BIT(0, TRANS_OPT_FORCE_IF_INCLUDES, ...)`; the macro is the string
    // "force-if-includes" (transport.h:242).
    super::LongOpt { name: "force-if-includes"        , neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "recurse-submodules",          neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "thin",                        neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "receive-pack",                neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "exec",                        neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "set-upstream",                neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "progress",                    neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "prune",                       neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "no-verify",                   neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "follow-tags",                 neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "signed",                      neg: true,  arg: super::Arg::Optional },
    super::LongOpt { name: "atomic",                      neg: true,  arg: super::Arg::None },
    super::LongOpt { name: "push-option",                 neg: true,  arg: super::Arg::Required },
    super::LongOpt { name: "ipv4",                        neg: false, arg: super::Arg::None },
    super::LongOpt { name: "ipv6",                        neg: false, arg: super::Arg::None },
];

/// The one `OPT_ALIAS()` group in `builtin_push_options[]`. `is_alias()`
/// (parse-options.c:471) reads it so `--a` does not report itself as ambiguous
/// between the alias and the option it aliases.
const ALIAS_GROUPS: &[&[&str]] = &[&["branches", "all"]];

const USAGE: &str = "usage: git push [<options>] [<repository> [<refspec>...]]\n\n    -v, --[no-]verbose    be more verbose\n    -q, --[no-]quiet      be more quiet\n    --[no-]repo <repository>\n                          repository\n    --[no-]all            push all branches\n    --[no-]branches       alias of --all\n    --[no-]mirror         mirror all refs\n    -d, --[no-]delete     delete refs\n    --[no-]tags           push tags (can't be used with --all or --branches or --mirror)\n    -n, --[no-]dry-run    dry run\n    --[no-]porcelain      machine-readable output\n    -f, --[no-]force      force updates\n    --[no-]force-with-lease[=<refname>:<expect>]\n                          require old value of ref to be at this value\n    --[no-]force-if-includes\n                          require remote updates to be integrated locally\n    --[no-]recurse-submodules (check|on-demand|no)\n                          control recursive pushing of submodules\n    --[no-]thin           use thin pack\n    --[no-]receive-pack <receive-pack>\n                          receive pack program\n    --[no-]exec <receive-pack>\n                          receive pack program\n    -u, --[no-]set-upstream\n                          set upstream for git pull/status\n    --[no-]progress       force progress reporting\n    --[no-]prune          prune locally removed refs\n    --no-verify           bypass pre-push hook\n    --verify              opposite of --no-verify\n    --[no-]follow-tags    push missing but relevant tags\n    --[no-]signed[=(yes|no|if-asked)]\n                          GPG sign the push\n    --[no-]atomic         request atomic transaction on remote side\n    -o, --[no-]push-option <server-specific>\n                          option to transmit\n    -4, --ipv4            use IPv4 addresses only\n    -6, --ipv6            use IPv6 addresses only\n\n";

/// `git push [<options>] [<repository> [<refspec>...]]` — upload commits and
/// update remote refs.
///
/// The object upload is a faithful port of git's `send-pack.c` (see
/// [`super::push_proto`]); this function is the porcelain around it: it parses the
/// option surface, resolves refspecs into concrete ref updates, runs the push,
/// advances the remote-tracking refs, and prints git's `To <url>` status block.
///
/// Implemented flags: `-f/--force`, `--force-with-lease[=…]`, `-n/--dry-run`,
/// `-d/--delete`, `--all`/`--branches`, `--tags`, `--follow-tags`, `-u/--set-upstream`,
/// `--repo=<r>`, `--porcelain`, and the refspec forms `src`, `src:dst`, `+src:dst`,
/// `:dst`. `--recurse-submodules=<check|on-demand|no|only>` is honored: `no` is a
/// plain push, `check` aborts while a submodule commit the push refers to is on none of the
/// submodule's remotes, `on-demand` pushes such submodules first, and `only` pushes them and
/// leaves the superproject alone (see [`recurse_into_submodules`]).
/// `--follow-tags` adds the annotated tags reachable from the refs being pushed
/// and missing from the remote (see [`append_followed_tags`]).
/// `--mirror`, `--prune`, `--atomic`, `--signed[=<mode>]` and `-o/--push-option`
/// are negotiated by [`super::push_proto`], which refuses the push when the
/// receiving end lacks the matching capability rather than downgrading it
/// silently; inert or already-matched flags (`--thin`, `-4/-6`, …) are accepted.
/// `--no-verify`/`--verify` drive the `pre-push` hook alone — git's
/// `TRANSPORT_PUSH_NO_HOOK` — and `--dry-run` does not suppress it: a hook that
/// refuses fails a dry run exactly as it fails a real push. The hook runs where
/// `transport_push()` runs it — after the ref advertisement has been matched, and
/// fed the refs that will actually be pushed with the values the remote
/// advertised ([`super::push_proto::PrePush`]). `--receive-pack=<path>` / `--exec=<path>` (else
/// `remote.<name>.receivepack`) reaches the transport, which runs it in place of
/// `git-receive-pack` on the other end.
///
/// The response is read as a `side-band-64k` stream whenever the server offers
/// one, so everything the server and its hooks write comes back as `remote: …`
/// lines on stderr, colored per `color.remote[.hint|.warning|.success|.error]`.
///
/// `--force-if-includes` is honored for real: alongside a `--force-with-lease`
/// whose expected value came from a remote-tracking ref, the tip the remote
/// advertises must also be reachable from the pushed ref's reflog, or the update
/// is rejected with `remote ref updated since checkout` (see
/// [`super::push_proto`]).
///
/// The `push.*` defaults honored here are `push.recurseSubmodules`,
/// `push.followTags`, `push.useForceIfIncludes`, `push.autoSetupRemote` (with
/// `push.default`), `push.gpgSign` and `push.pushOption`; an explicit
/// command-line flag always wins, because git reads config in `git_push_config`
/// *before* `parse_options`.
pub fn push(args: &[String]) -> Result<ExitCode> {
    // `parse_options()` answers `-h` before the command body runs, so this
    // precedes repository discovery and every other flag. `--` ends option
    // parsing, so an `-h` behind it is a plain argument. `--help-all` is tested
    // the same way: parse_options_step() gives it a `strcmp()` of its own ahead
    // of parse_long_opt(), which is why it is compared whole here instead of
    // going through `LONG_OPTS` (so `--help-a` stays an unknown option and
    // `--help-all=x` stays a rejected value). It renders `USAGE_FULL`, the same
    // block as `-h` because this option table has no `PARSE_OPT_HIDDEN` entry.
    if args
        .iter()
        .take_while(|a| a.as_str() != "--")
        .any(|a| a == "-h" || a == "--help-all")
    {
        return Ok(super::show_usage(USAGE));
    }

    let mut f = Flags::default();
    let mut positionals: Vec<String> = Vec::new();
    let mut end_of_options = false;
    // Whether `--recurse-submodules`/`--no-recurse-submodules` was given on the
    // command line; if so it wins over `push.recurseSubmodules` (git reads config
    // before parse_options, so the flag's assignment lands last).
    let mut recurse_explicit = false;
    let mut only_is_on_demand = false;
    // Same for `--follow-tags`/`--no-follow-tags` against `push.followTags`.
    let mut follow_tags_explicit = false;
    let mut force_if_includes_explicit = false;
    // Same for `--signed`/`--no-signed` against `push.gpgSign`.
    let mut signed_explicit = false;
    let mut i = 0;
    while i < args.len() {
        let typed = args[i].as_str();
        if end_of_options || !typed.starts_with('-') || typed == "-" {
            positionals.push(typed.to_string());
            i += 1;
            continue;
        }
        // Respell a unique abbreviation as the name it resolves to, so `--force-with-l`
        // reaches the same arm as `--force-with-lease`. The aliased form is needed
        // because `builtin_push_options[]` has an `OPT_ALIAS()`.
        let canonical;
        if let Some(code) = super::long_takes_no_value_aliased(typed, LONG_OPTS, ALIAS_GROUPS) {
            return Ok(code);
        }
        let a = match super::canonical_long_aliased(typed, LONG_OPTS, ALIAS_GROUPS) {
            super::Long::Name(name) => {
                canonical = name;
                canonical.as_ref()
            }
            super::Long::Ambiguous(first, second) => {
                return Ok(super::ambiguous_option(typed, &first, &second, USAGE))
            }
        };
        // Split `--opt=value` up front; a value-taking flag without `=` consumes
        // the next argv entry.
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) => (n, Some(v.to_string())),
            None => (a, None),
        };
        // `get_arg()`: the refusal is an `error:` line at 129 with no usage
        // block, and it names the option the way it was *typed* — `git push -o`
        // is ``switch `o'``, not ``option `-o'``.
        let mut take_value = |inline: Option<String>| -> Result<String> {
            if let Some(v) = inline {
                return Ok(v);
            }
            i += 1;
            Ok(super::value_at(args, i, name)?.to_string())
        };
        match name {
            "--" => end_of_options = true,
            "-f" | "--force" => f.force = true,
            "--no-force" => f.force = false,
            "-n" | "--dry-run" => f.dry_run = true,
            "--no-dry-run" => f.dry_run = false,
            "-d" | "--delete" => f.delete = true,
            "--no-delete" => f.delete = false,
            "--all" | "--branches" => f.all = true,
            "--no-all" | "--no-branches" => f.all = false,
            "--tags" => f.tags = true,
            "--no-tags" => f.tags = false,
            "--follow-tags" => {
                f.follow_tags = true;
                follow_tags_explicit = true;
            }
            "-u" | "--set-upstream" => f.set_upstream = true,
            "--no-set-upstream" => f.set_upstream = false,
            "--porcelain" => f.porcelain = true,
            "--no-porcelain" => f.porcelain = false,
            "--repo" => f.repo = Some(take_value(inline)?),
            // `OPT_STRING`: the negation resets the value to NULL.
            "--no-repo" => f.repo = None,
            "--force-with-lease" => {
                if let Err(msg) = parse_lease(&mut f.lease, inline)? {
                    eprintln!("error: {msg}");
                    return Ok(ExitCode::from(129));
                }
            }
            // `clear_cas_option()`: every entry and the bare form go.
            "--no-force-with-lease" => f.lease = Lease::default(),
            // Accepted, but inert here or already matched by the engine's behavior.
            "-v" | "--verbose" => f.verbosity = bump_verbosity(f.verbosity, true),
            // `--quiet` drives `transport->verbose` negative, which is what
            // `set_upstreams()` tests before printing its notice (transport.c:120).
            "-q" | "--quiet" => f.verbosity = bump_verbosity(f.verbosity, false),
            // `OPT__VERBOSITY()` points `-v` and `-q` at the one `verbosity` int,
            // and both negations are `*(int *)opt->value = 0`
            // (parse-options-cb.c `parse_opt_verbosity_cb`), so either one
            // clears whatever the other had set.
            "--no-verbose" | "--no-quiet" => f.verbosity = 0,
            // `transport_set_verbosity(transport, verbosity, progress)`: the flag
            // forces the meter on, `--no-progress` off, and with neither it
            // follows `isatty(2)` (transport.c). `send_pack()` passes it to
            // `pack-objects`, whose `Total …` summary is the only progress this
            // port produces.
            "--progress" => f.progress = Some(true),
            "--no-progress" => f.progress = Some(false),
            "--thin" => f.no_thin = false,
            "--no-thin" => f.no_thin = true,
            "-4" | "--ipv4" | "-6" | "--ipv6" => {}
            // `--no-verify` sets `TRANSPORT_PUSH_NO_HOOK`, which is the only
            // thing that suppresses the `pre-push` hook in `transport_push()`
            // (transport.c): `if (!(flags & TRANSPORT_PUSH_NO_HOOK)) run_pre_push_hook(…)`.
            // `--dry-run` does *not* skip it — git runs the hook and lets it veto
            // a dry run just as it vetoes a real one.
            "--no-verify" => f.no_verify = true,
            "--verify" => f.no_verify = false,
            // `--force-if-includes` only ever does anything alongside a
            // `--force-with-lease` that takes its expected value from the
            // remote-tracking ref (`apply_cas()` sets `check_reachable` exactly
            // there). Anywhere else git documents it as a no-op.
            "--force-if-includes" => {
                f.force_if_includes = true;
                force_if_includes_explicit = true;
            }
            "--no-force-if-includes" => {
                f.force_if_includes = false;
                force_if_includes_explicit = true;
            }
            "--no-signed" => {
                f.signed = push_proto::Signed::Never;
                signed_explicit = true;
            }
            "--no-atomic" => f.atomic = false,
            // `OPT_BIT(0, "mirror", &flags, …, (TRANSPORT_PUSH_MIRROR|TRANSPORT_PUSH_FORCE))`
            // (builtin/push.c:686-687): the option owns both bits, so `--no-mirror`
            // clears the force bit an earlier `-f` set, and `--mirror` sets it.
            "--no-mirror" => {
                f.mirror = false;
                f.force = false;
            }
            "--no-prune" => f.prune = false,
            "--no-follow-tags" => {
                f.follow_tags = false;
                follow_tags_explicit = true;
            }
            // `--receive-pack=<path>` and its hidden synonym `--exec`: the program
            // to run in place of `git-receive-pack` on the other end. git passes it
            // straight to `git_connect()` for the push direction, so it reaches the
            // transport rather than the protocol (`connect_setup()`, transport.c:314).
            "--receive-pack" | "--exec" => f.receive_pack = Some(take_value(inline)?),
            "--no-receive-pack" | "--no-exec" => f.receive_pack = None,
            "--recurse-submodules" => {
                let mode = take_value(inline)?;
                // `option_push_parse_recurse_submodules()` (builtin/push.c:452-472): a
                // push started by `push_submodule()` turns `only` into `on-demand` and
                // leaves every other mode alone.
                if mode == "only-is-on-demand" {
                    only_is_on_demand = true;
                } else {
                    f.recurse = parse_recurse("recurse-submodules", &mode)?;
                    recurse_explicit = true;
                }
            }
            "--no-recurse-submodules" => {
                f.recurse = Recurse::Off;
                recurse_explicit = true;
            }
            // `--mirror`/`--prune` synthesize deletions from the ref
            // advertisement; `--atomic` and `-o` are negotiated capabilities.
            // All four are refused by the wire layer when the server lacks the
            // capability rather than being silently downgraded.
            "--mirror" => {
                f.mirror = true;
                f.force = true;
            }
            "--prune" => f.prune = true,
            "--atomic" => f.atomic = true,
            "-o" | "--push-option" => {
                f.push_options.push(take_value(inline)?);
            }
            // `OPT_STRING_LIST`: the negation is `string_list_clear()`.
            "--no-push-option" => f.push_options.clear(),
            // `--signed[=<mode>]`: send a gpg-signed push certificate. The
            // modes are git's — `if-asked` only signs when the server offers a
            // nonce, plain/`true` insists on one.
            "--signed" => {
                // `option_parse_push_signed()`: `git_parse_maybe_bool()` first (words and any
                // integer, so `-0` is no and `2` is yes), then `if-asked`, else `die()`.
                f.signed = match inline.as_deref() {
                    None => push_proto::Signed::Always,
                    Some(v) => match crate::optint::maybe_bool(v) {
                        Some(true) => push_proto::Signed::Always,
                        Some(false) => push_proto::Signed::Never,
                        None if v.eq_ignore_ascii_case("if-asked") => push_proto::Signed::IfAsked,
                        None => crate::git_fatal!("bad signed argument: {v}"),
                    },
                };
                signed_explicit = true;
            }
            // A long name no table entry claims is `parse_options()`' own refusal —
            // the `error:` line and the block, both on stderr, exit 129 — not a gap
            // in this port. It is decided against the table rather than by spelling,
            // because the `PARSE_OPT_NONEG` entries have no `--no-` form to resolve.
            other if other.starts_with("--")
                && matches!(
                    super::resolve_long(LONG_OPTS, &other[2..]),
                    super::Resolved::Unknown
                ) =>
            {
                return Ok(super::unknown_option(typed, USAGE));
            }
            // Every remaining `-<chars>` token, walked the way
            // `parse_options_step()` walks a short cluster
            // (parse-options.c:1061-1107): each character is its own option, `-o`
            // swallows the rest of the token or the next argv element, and the
            // first character the table does not claim is named on its own,
            // against the synthetic `-<rest>` the C builds at :1095. This used to
            // be `zvcs: push: unsupported option "-a"` at exit 1.
            other if other.starts_with('-') && !other.starts_with("--") && other.len() > 1 => {
                for (off, c) in other.char_indices().skip(1) {
                    match c {
                        'f' => f.force = true,
                        'n' => f.dry_run = true,
                        'd' => f.delete = true,
                        'u' => f.set_upstream = true,
                        'v' => f.verbosity = bump_verbosity(f.verbosity, true),
                        'q' => f.verbosity = bump_verbosity(f.verbosity, false),
                        // `-4`/`-6` are `OPT_SET_INT` over the transport's address
                        // family, which this port does not select on; accepted
                        // and inert, exactly as in the single-token arm above.
                        '4' | '6' => {}
                        'o' => {
                            let rest = &other[off + c.len_utf8()..];
                            let v = match rest.is_empty() {
                                true => {
                                    i += 1;
                                    super::value_at(args, i, "-o")?.to_string()
                                }
                                false => rest.to_string(),
                            };
                            f.push_options.push(v);
                            break;
                        }
                        'h' => return Ok(super::show_usage(USAGE)),
                        _ => {
                            return Ok(super::unknown_option(
                                &format!("-{}", &other[off..]),
                                USAGE,
                            ))
                        }
                    }
                }
            }
            other => bail!("unsupported option {other:?}"),
        }
        i += 1;
    }
    // `push_with_options()` tests `verbosity > 0` and `transport_set_verbosity()`
    // turns `verbosity < 0` into `transport->verbose < 0`; nothing reads the
    // magnitude beyond that.
    f.verbose = f.verbosity > 0;
    f.quiet = f.verbosity < 0;

    // `RUN_SETUP`: the repository is found before `cmd_push()` looks at an option.
    let mut repo = crate::setup::discover()?;
    // The remote-tracking refs a push advances are logged with
    // `git_committer_info(0)`, which falls back to the system identity; gix
    // refuses the whole edit instead, silently dropping the tracking update.
    crate::ensure_reflog_identity(&mut repo);

    // ```c
    // die_for_incompatible_opt4(deleterefs, "--delete",
    //                           tags, "--tags",
    //                           flags & TRANSPORT_PUSH_ALL, "--all/--branches",
    //                           flags & TRANSPORT_PUSH_MIRROR, "--mirror");
    // if (deleterefs && argc < 2)
    //         die(_("--delete doesn't make sense without any refs"));
    // ```
    //
    // (`cmd_push()`, builtin/push.c:728-733.) Only the command-line `--mirror` is
    // in play here; `remote.<name>.mirror` is added per remote later. `argc`
    // counts the positionals, so a `--repo` never stands in for a ref.
    if let Some(msg) = crate::parseopt::incompatible_options(&[
        (f.delete, "--delete"),
        (f.tags, "--tags"),
        (f.all, "--all/--branches"),
        (f.mirror, "--mirror"),
    ]) {
        crate::git_fatal!("{msg}");
    }
    if f.delete && positionals.len() < 2 {
        crate::git_fatal!("--delete doesn't make sense without any refs");
    }

    // `add_remote_or_group()` / `pushremote_get()` (builtin/push.c:747-777) are the
    // first remote lookups, and the first lookup runs remote.c's `read_config()`.
    crate::cmd_config::read_remote_config(&repo).map_err(|r| r.into_error())?;

    // ```c
    // if (argc > 0) {
    //         repo = argv[0];
    //         set_refspecs(argv + 1, argc - 1, repo);
    // }
    // ```
    //
    // (`cmd_push()`, builtin/push.c:652-655.) `--repo` only seeds `repo`; a
    // positional repository overwrites it, and the refspecs always start at the
    // second positional. So `push --repo=origin origin veto` pushes `veto` to
    // `origin`, never a refspec named `origin`.
    let explicit_repo = !positionals.is_empty() || f.repo.is_some();
    let remote_name: String = match positionals.first().cloned().or_else(|| f.repo.clone()) {
        // builtin/push.c:795-797: `pushremote_get(repo)` came back NULL. Only an
        // empty name does: `remotes_remote_get_1()` (remote.c:822-826) aliases a
        // given name with no url to itself, and `add_url()` (remote.c:75-81)
        // takes the empty url as a reset, so the remote stays invalid.
        Some(r) if !push_remote_valid(&repo, &r) => {
            crate::git_fatal!("bad repository '{r}'");
        }
        Some(r) => r,
        None => match default_push_remote(&repo) {
            // builtin/push.c:801-803: a `branch.<name>.pushRemote`,
            // `remote.pushDefault` or `branch.<name>.remote` set to the empty
            // string fails the same test, so `pushremote_get(NULL)` is NULL.
            Some(name) if push_remote_valid(&repo, &name) => name,
            _ => {
                // builtin/push.c:761-777: `pushremote_get(NULL)` came back NULL.
                eprintln!(
                    "fatal: No configured push destination.\n\
                     Either specify the URL from the command-line or configure a remote repository using\n\n    \
git remote add <name> <url>\n\n\
                     and then push using the remote name\n\n    \
git push <name>\n\n\
                     To push to multiple remotes at once, configure a remote group using\n\n    \
git config remotes.<groupname> \"<remote1> <remote2>\"\n\n\
                     and then push using the group name\n\n    \
git push <groupname>\n"
                );
                return Ok(ExitCode::from(128));
            }
        },
    };
    let typed: Vec<String> = positionals.into_iter().skip(1).collect();

    // 2.56 `cmd_push()` (builtin/push.c:773-784): a repository argument that is
    // neither a remote nor a group gets `die_if_repo_looks_like_ref()` before it
    // is tried as a URL or path — only while the advice is enabled.
    if explicit_repo
        && !super::fetch::add_remote_or_group(&repo, &remote_name, &mut Vec::new())
        && crate::advice::Advice::PushRepoLooksLikeRef.enabled_in(&repo)
    {
        if let Some(head) = die_if_repo_looks_like_ref(&repo, &remote_name) {
            f.looked_up.push(head);
        }
    }

    // Honor the `push.*` config defaults for flags not given explicitly. An
    // explicit command-line flag always wins: git reads config in `git_push_config`
    // before `parse_options`, so the flag's assignment lands after the config's.
    {
        let snap = repo.config_snapshot();

        // `push.recurseSubmodules` — the default for `--recurse-submodules`, parsed
        // with git's own value parser (`parse_push_recurse_submodules_arg` is
        // `parse_push_recurse`, which `parse_recurse` ports). The flag overrides it.
        if !recurse_explicit {
            if let Some(v) = snap.string("push.recurseSubmodules") {
                f.recurse = parse_recurse("push.recursesubmodules", &v.to_string())?;
            }
        }
        if only_is_on_demand && f.recurse == Recurse::Only {
            crate::fatal::write_report(
                "warning: ",
                "recursing into submodule with push.recurseSubmodules=only; using on-demand instead",
            );
            f.recurse = Recurse::OnDemand;
        }

        // `push.followTags` — the default for `--follow-tags`
        // (`git_push_config`: `TRANSPORT_PUSH_FOLLOW_TAGS`). The flag, in
        // either direction, overrides it.
        if !follow_tags_explicit {
            if let Some(on) = snap.boolean("push.followTags") {
                f.follow_tags = on;
            }
        }

        // `push.useForceIfIncludes` — the default for `--force-if-includes`
        // (`git_push_config`: `TRANSPORT_PUSH_FORCE_IF_INCLUDES`, builtin/push.c:537).
        // The flag, in either direction, overrides it.
        if !force_if_includes_explicit {
            if let Some(on) = snap.boolean("push.useForceIfIncludes") {
                f.force_if_includes = on;
            }
        }

        // `push.gpgSign` — the default for `--signed`. git's `git_push_config`
        // runs the value through `git_parse_maybe_bool` and maps false/true to
        // NEVER/ALWAYS, the literal `if-asked` to IF_ASKED, and dies on anything
        // else. `--signed` in any form is parsed afterwards and so wins.
        if !signed_explicit {
            if let Some(v) = snap.string("push.gpgSign") {
                let v = v.to_str_lossy().into_owned();
                f.signed = match maybe_bool(&v) {
                    Some(false) => push_proto::Signed::Never,
                    Some(true) => push_proto::Signed::Always,
                    None if v.eq_ignore_ascii_case("if-asked") => push_proto::Signed::IfAsked,
                    None => crate::git_fatal!("invalid value for 'push.gpgSign'"),
                };
            }
        }

        // `push.pushOption` — the default list for `-o/--push-option`. git reads
        // it with `parse_transport_option`, where an empty value *clears* what
        // earlier occurrences accumulated, and then picks the command-line list
        // over the configured one whole (`push_options_cmdline.nr ? … : …`) —
        // the two are never merged.
        if f.push_options.is_empty() {
            f.push_options = snap
                .plumbing()
                .strings("push.pushOption")
                .unwrap_or_default()
                .iter()
                .map(|v| v.to_str_lossy().into_owned())
                .fold(Vec::new(), |mut acc, value| {
                    if value.is_empty() {
                        acc.clear();
                    } else {
                        acc.push(value);
                    }
                    acc
                });
        }

        // `push.autoSetupRemote` arms `TRANSPORT_PUSH_AUTO_UPSTREAM` (builtin/push.c:501-504).
        // It is not `--set-upstream`: `setup_default_push_refspecs()` turns it into
        // `TRANSPORT_PUSH_SET_UPSTREAM` only for a default push whose branch has no
        // upstream (builtin/push.c:283-284), and until then it only relaxes
        // `get_upstream_ref()`. See [`default_push_refspec`].
        f.auto_upstream = snap.boolean("push.autoSetupRemote") == Some(true);
    }

    // git validates the push-option list once, after the command line and
    // `push.pushOption` have been reconciled, so a configured value is checked too.
    if f.push_options.iter().any(|o| o.contains('\n')) {
        crate::git_fatal!("push options must not have new line characters");
    }

    // ```c
    // if (r->mirror)
    //         inner_flags |= (TRANSPORT_PUSH_MIRROR|TRANSPORT_PUSH_FORCE);
    //
    // if (inner_flags & TRANSPORT_PUSH_ALL) {
    //         if (argc >= 2)
    //                 die(_("--all can't be combined with refspecs"));
    // }
    // if (inner_flags & TRANSPORT_PUSH_MIRROR) {
    //         if (argc >= 2)
    //                 die(_("--mirror can't be combined with refspecs"));
    // }
    // ```
    //
    // (`cmd_push()`, builtin/push.c:805-820.) `remote.<name>.mirror` is `--mirror`
    // written into the configuration, and it arms the force bit alongside it — a
    // mirror that could not rewind would not be a mirror. Both refusals test the
    // positional count, not the refspec list, so they come before `set_refspecs()`
    // gets to parse (and refuse) a single refspec, and they cover the configured
    // mirror as well as the option.
    if repo
        .config_snapshot()
        .boolean(&format!("remote.{remote_name}.mirror"))
        == Some(true)
    {
        f.mirror = true;
        f.force = true;
    }
    if f.all && !typed.is_empty() {
        crate::git_fatal!("--all can't be combined with refspecs");
    }
    if f.mirror && !typed.is_empty() {
        crate::git_fatal!("--mirror can't be combined with refspecs");
    }

    // `parse_refspec()` (refspec.c) rejects a push refspec whose destination is
    // present but empty:
    //
    // ```c
    // if (!item->dst)
    //         ;                       /* no colon at all: dst is the src */
    // else if (!*item->dst)
    //         return 0;               /* "src:" — invalid */
    // ```
    //
    // and `refspec_item_init_or_die()` turns that into
    // `die("invalid refspec '%s'", refspec)`. The one spelling that survives is
    // `:` (or `+:`) on its own, which the function special-cases above that block
    // as the *matching* refspec.
    //
    // The rest of the push branch of `parse_refspec()` applies too: a refspec
    // with no destination must have a source that is itself a valid ref name,
    // so `git push origin ./.remote.git` dies here rather than failing to match.
    // `--delete <ref>` reaches the same parser as `:<ref>` (`set_refspecs()`,
    // builtin/push.c:118-121), after its own plain-name refusal.
    //
    // Those checks run inside `set_refspecs()` (builtin/push.c:104-138), one
    // argument at a time, together with its two other refusals:
    //
    // ```c
    // if (!strcmp("tag", ref)) {
    //         if (nr <= ++i)
    //                 die(_("tag shorthand without <tag>"));
    //         ref = refs[i];
    //         if (deleterefs)
    //                 refspec_appendf(&rs, ":refs/tags/%s", ref);
    //         else
    //                 refspec_appendf(&rs, "refs/tags/%s", ref);
    // } else if (deleterefs) {
    //         if (strchr(ref, ':') || !*ref)
    //                 die(_("--delete only accepts plain target ref names"));
    //         refspec_appendf(&rs, ":%s", ref);
    // }
    // ```
    //
    // `tag <name>` becomes `refs/tags/<name>`; under `--delete` the colon is added
    // later, by the deletion requests, as for every other `--delete` argument.
    let mut specs: Vec<String> = Vec::with_capacity(typed.len());
    let mut args = typed.into_iter();
    while let Some(arg) = args.next() {
        let spec = match arg.as_str() {
            "tag" => match args.next() {
                Some(name) => format!("refs/tags/{name}"),
                None => crate::git_fatal!("tag shorthand without <tag>"),
            },
            _ if f.delete && (arg.contains(':') || arg.is_empty()) => {
                crate::git_fatal!("--delete only accepts plain target ref names")
            }
            _ => arg,
        };
        let as_parsed = match f.delete {
            true => format!(":{spec}"),
            false => spec.clone(),
        };
        if !push_refspec_is_valid(&as_parsed, repo.object_hash().len_in_hex()) {
            crate::git_fatal!("invalid refspec '{as_parsed}'");
        }
        specs.push(spec);
    }

    // Not a configured remote, so the name is a URL or a path. Whether that path
    // is a repository is not decided here: git only finds out inside
    // `git_connect()`, which `transport_push()` reaches after `check_push_refs()`
    // — see the refusal ahead of `build_requests()` below.
    let remote = match repo.find_remote(remote_name.as_str()) {
        Ok(r) => r,
        Err(_) => repo.remote_at(remote_name.as_str())?,
    };
    // `transport->url`, which every `failed to push some refs to '%s'` names.
    let transport_url = remote
        .url(Direction::Push)
        .or_else(|| remote.url(Direction::Fetch))
        .map(|u| u.to_bstring().to_string())
        .unwrap_or_else(|| remote_name.to_string());

    // `transport_check_allowed()` for the push direction. git reaches it from the
    // same `git_connect()`, so `protocol.<name>.allow` gates a push exactly as it
    // gates a fetch.
    if let Some(remote_url) = remote
        .url(gix::remote::Direction::Push)
        .or_else(|| remote.url(gix::remote::Direction::Fetch))
    {
        if let Some(code) = crate::setup::check_url_allowed(remote_url) {
            return Ok(code);
        }
    }

    // ```c
    // if (!push_refspec->nr && !(flags & TRANSPORT_PUSH_ALL)) {
    //         if (remote->push.nr) {
    //                 push_refspec = &remote->push;
    //         } else if (!(flags & TRANSPORT_PUSH_MIRROR))
    //                 setup_default_push_refspecs(&flags, remote);
    // }
    // ```
    //
    // (`do_push()`, builtin/push.c:431-436.) With nothing on the command line,
    // `remote.<name>.push` decides what is pushed, and only when that is unset does
    // `push.default` get a say. `--tags` has already put `refs/tags/*` in the list by this
    // point (builtin/push.c:825-826), which is why it takes neither.
    //
    // `--mirror` skips only the `push.default` fallback, not the configured
    // refspecs: a mirror remote with `remote.<name>.push` pushes what those
    // refspecs name, forced, and deletes every advertised ref they leave unmatched.
    let specs: Vec<String> = if specs.is_empty() && !f.all && !f.tags && !f.delete {
        let configured = configured_push_refspecs(&repo, remote_name.as_str());
        match configured.is_empty() {
            false => configured,
            true if f.mirror => specs,
            true => match default_push_refspec(&repo, remote_name.as_str(), &mut f)? {
                Ok(specs) => specs,
                Err(code) => return Ok(code),
            },
        }
    } else {
        specs
    };

    // ```c
    // if (!strcmp(refspec, ":")) {
    //         item->matching = 1;
    //         return 1;
    // }
    // ```
    //
    // (`parse_refspec()`, refspec.c:73-76, reached after the leading `+` has been
    // stripped.) `:` is not a source and a destination that are both empty — it is
    // the *matching* refspec, and `match_push_refs()` expands it against the
    // advertisement: every local branch the remote already carries, and nothing
    // created. It is taken out of the list here because there is nothing for the
    // request builder to resolve; `send_pack` receives it as a flag.
    // `rs->items[i].raw`, which `push_unpushed_submodules()` hands on: `--tags` first
    // (builtin/push.c:825-826), a `--delete` argument with its colon.
    let raw_refspecs: Vec<String> = f
        .tags
        .then(|| "refs/tags/*".to_string())
        .into_iter()
        .chain(specs.iter().map(|spec| match f.delete {
            true => format!(":{spec}"),
            false => spec.clone(),
        }))
        .collect();
    let specs: Vec<String> = {
        let mut kept = Vec::with_capacity(specs.len());
        for spec in specs {
            match spec.as_str() {
                ":" => f.matching = Some(false),
                "+:" => f.matching = Some(true),
                _ => kept.push(spec),
            }
        }
        kept
    };

    // ```c
    // if (verbosity > 0)
    //         fprintf(stderr, _("Pushing to %s\n"), anon_url);
    // ```
    //
    // (`push_with_options()`, builtin/push.c:386-387.) It sits between
    // `setup_default_push_refspecs()` — which `do_push()` runs first, so
    // `push.default=nothing` still dies without announcing a destination — and
    // `transport_push()`, so it precedes `check_push_refs()`, the `pre-push`
    // hook and every refusal the transport raises.
    if f.verbose {
        eprintln!("Pushing to {transport_url}");
    }

    // Build the concrete updates, plus the (local-branch, remote-ref) pairs that
    // `--set-upstream` records after a successful push.
    //
    // ```c
    // error(_("src refspec %s does not match any"), rs->src);
    // ```
    //
    // (`match_explicit()`, remote.c.) It is an `error()`, not a `die()`: the refspec is
    // dropped, `match_push_refs()` returns non-zero, and `push_with_options()` closes with
    // its own `failed to push some refs` line at exit 1.
    //
    // ```c
    // local_refs = get_local_heads();
    //
    // if (check_push_refs(local_refs, rs) < 0)
    //         goto done;
    //
    // refspec_ref_prefixes(rs, &transport_options.ref_prefixes);
    //
    // remote_refs = transport->vtable->get_refs_list(transport, 1,
    //                                                &transport_options);
    // ```
    //
    // (`transport_push()`, transport.c:1300-1311.) Every explicit source is
    // matched against the local refs *before* the transport is opened, and
    // `check_push_refs()` ORs the results rather than stopping at the first
    // (remote.c:1572-1587), so each refspec that names nothing gets its own
    // `error:` line — and a destination that is not even a repository is never
    // looked at.
    // `--delete <ref>` is `:<ref>` in git's refspec list — an empty source,
    // which `match_explicit_lhs()` accepts — so there is nothing to check.
    if !f.delete && !check_push_refs(&repo, &specs) {
        PushFailure::without_rejections().report(&transport_url);
        return Ok(ExitCode::from(1));
    }

    // `get_refs_list()` → `git_connect()`: a local destination that is not a
    // repository dies in `enter_repo()`, and `die_initial_contact()` follows.
    // The vendored transport reports one Rust-level metadata error instead, so
    // git's block and its 128 are reproduced here — ahead of the `pre-push`
    // hook, which `transport_push()` runs only once the advertisement is in
    // hand (transport.c:1335-1339). The configured URL is tested as well as a
    // bare path: `remote.origin.url = ./peer` read from a directory where
    // `./peer` does not exist is the same refusal.
    if let Some(bad) = super::send_pack::local_dest_that_is_not_a_repository(
        &transport_url,
        crate::setup::setup_cwd(&repo).as_deref(),
    ) {
        return Ok(crate::transport_err::enter_repo_fatal(&bad));
    }

    let (mut requests, upstreams) = match build_requests(&repo, &f, &specs) {
        Ok(pair) => pair,
        Err(e) => {
            // Both refusals `match_explicit()` can raise are `error()`s that leave
            // the push to fail with the same trailer; only the first line differs.
            let first_line = e
                .downcast_ref::<SrcRefspecMissing>()
                .map(ToString::to_string)
                .or_else(|| e.downcast_ref::<SrcRefspecAmbiguous>().map(ToString::to_string));
            match first_line {
                Some(line) => {
                    let url = remote
                        .url(Direction::Push)
                        .or_else(|| remote.url(Direction::Fetch))
                        .map(|u| u.to_bstring().to_string())
                        .unwrap_or_else(|| remote_name.to_string());
                    eprintln!("error: {line}");
                    PushFailure::without_rejections().report(&url);
                    return Ok(ExitCode::from(1));
                }
                None => return Err(e),
            }
        }
    };

    // Resolve `--force-with-lease` into each request's expected old value.
    if !f.lease.is_empty() {
        for req in &mut requests {
            req.expected = lease_for(&repo, &remote, &f.lease, &req.name);
        }
        // `--force-if-includes` turns each of those leases into an additional
        // reachability check (`check_if_includes_upstream`) over the reflog of the
        // ref being pushed. `apply_cas()` arms it on exactly one branch: a lease
        // whose expected value came from a remote-tracking ref that was actually
        // read (remote.c:2837, :2851). An explicit `<ref>:<expect>`, or a tracking
        // ref that does not exist, leaves it disarmed — which is why git documents
        // the flag as a no-op there.
        //
        // The check itself needs the tip the remote advertises, so it runs in
        // `push_proto`; all that is decided here is which tracking ref each
        // request is measured against.
        if f.force_if_includes {
            for req in &mut requests {
                if !lease_uses_tracking(&f.lease, &req.name) {
                    continue;
                }
                req.check_reachable = tracking_ref_for(&remote, &req.name)
                    .filter(|name| repo.find_reference(name.as_str()).is_ok());
            }
        }
    }

    // A refspec that matches nothing is not an error: `git push --tags` in a repository
    // with no tags, or a `--prune` whose pattern covers no local ref, reaches the transport
    // with an empty update list and comes back `Everything up-to-date` — after the prune
    // deletions the advertisement still calls for. Only `setup_default_push_refspecs()`
    // refuses to invent a refspec, and it does so with its own messages.

    // Every ref this repository still has, for the `--mirror`/`--prune` deletion
    // decision: an advertised ref absent from this set has no local counterpart.
    let local_refs: std::collections::HashSet<String> = repo
        .references()?
        .all()?
        .filter_map(|r| r.ok())
        .filter_map(|r| r.name().as_bstr().to_str().ok().map(str::to_owned))
        .collect();
    let delete_scope = if f.mirror && !specs.is_empty() {
        Some(push_proto::DeleteScope::Unmatched)
    } else if f.mirror {
        Some(push_proto::DeleteScope::All)
    } else if f.prune {
        // git prunes only within the namespaces the push's refspecs actually
        // COVER — a pattern refspec (`refs/heads/*:refs/heads/*`, which is what
        // `--all` and the configured default expand to). An explicit single-ref
        // push like `git push --prune origin main` covers exactly that one ref,
        // so it prunes nothing; deleting the rest of the namespace there would
        // destroy remote branches stock git leaves alone.
        //
        // ```c
        // if (item->pattern) {
        //         const char *dst_side = item->dst ? item->dst : item->src;
        //         …
        //         match = match_name_with_pattern(dst_side, ref->name, item->src, &name);
        // ```
        //
        // (`get_ref_match()`, remote.c:1381-1391.) Only a *pattern* refspec and
        // the matching refspec answer the prune scan, so a plain
        // `git push --prune origin main` still prunes nothing. The refspecs are
        // carried across as written — the reverse mapping needs both sides, not
        // the destination prefix alone.
        let mut prune_specs: Vec<push_proto::PruneSpec> = specs
            .iter()
            .filter_map(|s| {
                let body = s.strip_prefix('+').unwrap_or(s);
                let (src, dst) = body.rsplit_once(':').unwrap_or((body, body));
                (src.contains('*') && dst.contains('*')).then(|| push_proto::PruneSpec::Pattern {
                    src: src.to_string(),
                    dst: dst.to_string(),
                })
            })
            .collect();
        if f.all {
            prune_specs.push(push_proto::PruneSpec::Matching);
        }
        if prune_specs.is_empty() {
            None
        } else {
            Some(push_proto::DeleteScope::Prune(prune_specs))
        }
    } else {
        None
    };
    // `remote.<name>.receivepack` is the default for `--receive-pack`
    // (`transport_get`, transport.c:1252-1254: the smart option starts at
    // `git-receive-pack` and the remote's value replaces it). The flag wins,
    // because `set_git_option(TRANS_OPT_RECEIVEPACK)` runs afterwards.
    let receive_pack = f.receive_pack.clone().or_else(|| {
        repo.config_snapshot()
            .plumbing()
            .string_by("remote", Some(remote_name.as_str().into()), "receivepack")
            .map(|v| v.to_string())
    });
    // `args.negotiation_include` / `args.negotiation_restrict` are the remote's own
    // `parse_transport_option()` lists (remote.c:577-582), which `git_transport_push()`
    // hands `send_pack()` (transport.c:969-970). A push through a remote helper runs
    // `git send-pack` as the helper's child instead, and that leaves both unset.
    let (negotiation_include, negotiation_restrict) = if push_proto::through_remote_helper(&transport_url) {
        (Vec::new(), Vec::new())
    } else {
        let list = |key: &str| -> Vec<String> {
            repo.config_snapshot()
                .strings(&format!("remote.{remote_name}.{key}"))
                .unwrap_or_default()
                .iter()
                .map(|v| v.to_str_lossy().into_owned())
                .fold(Vec::new(), |mut acc, value| {
                    // An empty value clears what the earlier ones accumulated.
                    if value.is_empty() {
                        acc.clear();
                    } else {
                        acc.push(value);
                    }
                    acc
                })
        };
        (list("negotiationInclude"), list("negotiationRestrict"))
    };
    let send_opts = push_proto::SendOptions {
        atomic: f.atomic,
        signed: f.signed,
        push_options: f.push_options.clone(),
        recurse_only: f.recurse == Recurse::Only,
        delete_scope,
        local_refs,
        receive_pack,
        // ```c
        // if (pat->matching) {
        //         if (!send_mirror && !starts_with(ref->name, "refs/heads/"))
        //                 return NULL;
        //         name = xstrdup(ref->name);
        // }
        // ```
        //
        // (`get_ref_match()`, remote.c.) The candidate set for a matching refspec
        // is `refs/heads/` alone — tags and remote-tracking refs are `--mirror`'s
        // business — and each branch keeps its own name on the far side. Which of
        // them are actually pushed is decided against the advertisement one layer
        // down.
        matching: f.matching.map(|force| push_proto::Matching {
            force,
            branches: local_branch_tips(&repo),
        }),
        progress: f.progress.unwrap_or_else(|| {
            use std::io::IsTerminal;
            std::io::stderr().is_terminal()
        }) && !f.quiet,
        // `transport_set_option(transport, TRANS_OPT_THIN, thin ? "yes" : NULL)`
        // (builtin/push.c:380) reaches `git_transport_push()` only; a helper keeps
        // its own `options.thin = 1` (remote-curl.c:1573).
        thin: !f.no_thin || push_proto::through_remote_helper(&transport_url),
        verbosity: f.verbosity,
        negotiation_include,
        negotiation_restrict,
        send_pack_match: None,
    };
    // `transport_push()`'s steps between the match and `push_refs()`
    // (transport.c:1479-1531), which `push_proto::send_pack` calls back into once
    // every ref has its status: the `pre-push` hook, then the submodule checks.
    //
    // The hook receives `<remote> <url>` as arguments and one
    // `<local-ref> <local-sha> <remote-ref> <remote-sha>` line per ref that will
    // be pushed ([`push_proto::PrePushRef`]); a non-zero exit aborts the push.
    // Gated on `--no-verify` alone (`TRANSPORT_PUSH_NO_HOOK`), never on
    // `--dry-run`: git runs the hook for a dry run too, so a hook that refuses
    // makes `push --dry-run` fail exactly as a real push would.
    let mut between_match_and_push = |lines: &[push_proto::PrePushRef]| -> Result<Option<ExitCode>> {
        if !f.no_verify {
            // ```c
            // strbuf_addf(&data->buf, "%s %s %s %s\n",
            //             r->peer_ref->name, oid_to_hex(&r->new_oid),
            //             r->name, oid_to_hex(&r->old_oid));
            // ```
            //
            // (`pre_push_hook_feed_stdin()`, transport.c:1364-1366.) The first
            // field is the *local* ref (`(delete)` for a deletion), the third the
            // remote one, and the last the value the remote advertised.
            let payload: String = lines
                .iter()
                .map(|l| format!("{} {} {} {}\n", l.local, l.new, l.remote, l.old))
                .collect();
            if !crate::hooks::run(&repo, "pre-push", &[&remote_name, &transport_url], Some(payload.as_bytes()))? {
                // `transport_push()` returns -1, and `push_with_options()` closes
                // with the same summary line every other push failure ends on:
                // `error(_("failed to push some refs to '%s'"), transport->url)`.
                PushFailure::without_rejections().report(&transport_url);
                return Ok(Some(ExitCode::from(1)));
            }
        }


        recurse_into_submodules(&repo, &f, &remote_name, &requests, lines, &raw_refspecs)?;
        Ok(None)
    };

    let outcome = push_proto::send_pack(
        &repo,
        &remote,
        &requests,
        f.dry_run,
        &send_opts,
        Some(&mut between_match_and_push),
    )?;
    if let Some(code) = outcome.aborted {
        return Ok(code);
    }
    // `match_push_refs()` failed: its `error()`s, then `push_with_options()`'s
    // summary (builtin/push.c:393-394). No status block, no `Done`.
    if outcome.match_failed {
        for s in &outcome.statuses {
            if let Err(reason) = &s.result {
                eprintln!("error: {reason}");
                if let Some(hint) = &s.hint {
                    crate::advice::print_hint(hint);
                }
            }
        }
        PushFailure::without_rejections().report(&transport_url);
        return Ok(ExitCode::from(1));
    }
    // `git_transport_push()` ORs in `finish_connect()` (transport.c:957), and the receive-pack
    // that `send_pack()` left without a command list died, so `push_with_options()` reports
    // the failure (builtin/push.c:393-394). With no refs there is no status block, no
    // upstream and no tracking ref.
    if outcome.no_refs {
        PushFailure::without_rejections().report(&transport_url);
        return Ok(ExitCode::from(1));
    }

    // `transport_push` finishes in this order: print the status block, then
    // `set_upstreams()`, then the tracking refs (transport.c:1545-1558). The
    // order is observable — with `--porcelain` both the status block and the
    // `-u` notice go to stdout — so the report runs first here too.
    //
    // A dry run performs no local writes, but `set_upstreams()` still runs for
    // it: `pretend` makes it report what it *would* configure, while the
    // tracking-ref update is skipped outright.
    let (code, trailer, failure) = if f.porcelain {
        report_porcelain(&repo, &outcome, f.quiet)?
    } else {
        report(&repo, &outcome, f.verbose, f.quiet)?
    };
    // send-pack died under remote-curl ([`push_proto::Outcome::helper_ended`]). A dead remote-curl never answers
    // the `push` command, so `push_update_refs_status()` returns 1 (transport-helper.c:946-958), and with
    // `push_ret` set there is neither `Done` nor `Everything up-to-date` (transport.c:1560-1564) and
    // `push_with_options()` reports the failure (builtin/push.c:392-397). One that answered with its empty status
    // list leaves `push_ret` alone, but `transport_disconnect()` finds it exited 128 (transport-helper.c:246-268),
    // which fails the push without another word (builtin/push.c:400-403).
    let (code, trailer, failure) = match outcome.helper_ended {
        Some(true) => (
            ExitCode::from(1),
            false,
            Some(failure.unwrap_or_else(PushFailure::without_rejections)),
        ),
        Some(false) => (ExitCode::from(1), trailer, failure),
        None => (code, trailer, failure),
    };
    if f.set_upstream {
        record_upstreams(&repo, &remote_name, &outcome, &upstreams, f.dry_run, f.quiet);
    }
    if !f.dry_run && f.recurse != Recurse::Only {
        match remote_for_push_tracking(&repo, &remote, remote_name.as_str()) {
            Some(configured) => update_tracking_refs(&repo, &configured, &outcome, f.verbose),
            None => update_tracking_refs(&repo, &remote, &outcome, f.verbose),
        }
    }
    // ```c
    // if (porcelain && !push_ret)
    //         puts("Done");
    // else if (!quiet && !ret && !transport_refs_pushed(remote_refs))
    //         fprintf(stderr, "Everything up-to-date\n");
    // ```
    //
    // (`transport_push()`, transport.c:1560-1564.) Both closing lines come after
    // `set_upstreams()` and the tracking-ref writes, so `git push -v` that moved
    // nothing prints `updating local tracking ref …` *above* `Everything
    // up-to-date`.
    if trailer {
        if f.porcelain {
            println!("Done");
        } else {
            eprintln!("Everything up-to-date");
        }
    }
    // `push_with_options()` speaks once `transport_push()` has returned — after the
    // status block, the upstreams, the tracking refs and `Done` — with the failure
    // line and then the one advice paragraph the rejections call for
    // (builtin/push.c:392-409).
    if let Some(failure) = failure {
        failure.report(&outcome.url);
    }
    Ok(code)
}

/// The push flag state.
#[derive(Default)]
struct Flags {
    /// Remotes `make_remote()` registered as a side effect of a lookup before
    /// `setup_default_push_refspecs()` runs: remote.c keeps every name it was
    /// asked about, and `remotes_remote_for_branch()` counts them.
    looked_up: Vec<String>,
    force: bool,
    dry_run: bool,
    /// `--progress` forced on / `--no-progress` forced off / unset = follow
    /// `isatty(2)` on stderr, as `transport_set_verbosity()` does.
    progress: Option<bool>,
    /// `--no-thin`: git's `static int thin = 1` cleared (builtin/push.c:59, :727).
    /// Stated in the negative so `Default` keeps git's default.
    no_thin: bool,
    /// `--no-verify`, git's `TRANSPORT_PUSH_NO_HOOK`: skip the `pre-push` hook.
    /// Independent of `dry_run` — a dry run still runs the hook.
    no_verify: bool,
    delete: bool,
    all: bool,
    tags: bool,
    mirror: bool,
    /// `OPT__VERBOSITY()`'s single counter, which `-v` and `-q` share:
    ///
    /// ```c
    /// if (unset)
    ///         *target = 0;
    /// else if (opt->short_name == 'v') {
    ///         if (*target >= 0)
    ///                 (*target)++;
    ///         else
    ///                 *target = 1;
    /// } else {
    ///         if (*target <= 0)
    ///                 (*target)--;
    ///         else
    ///                 *target = -1;
    /// }
    /// ```
    ///
    /// (`parse_opt_verbosity_cb()`, parse-options-cb.c:72-85.) Each flag *resets*
    /// across the sign boundary rather than cancelling one step of the other, so
    /// `-q -v` is verbose, `-v -q` is quiet, and `-q -q -v` is verbose again.
    /// [`Flags::verbose`] and [`Flags::quiet`] are read off it after parsing, as
    /// `push_with_options()` reads `verbosity > 0` and `transport->verbose < 0`.
    verbosity: i32,
    verbose: bool,
    /// `transport->verbose < 0`, which gates three things: the whole `To <url>`
    /// status block unless a ref that reached the transport failed
    /// (transport.c:1545), the `Everything up-to-date` summary (:1562), and the
    /// `set up to track` notice `--set-upstream` prints (:120).
    quiet: bool,
    prune: bool,
    atomic: bool,
    signed: push_proto::Signed,
    push_options: Vec<String>,
    follow_tags: bool,
    set_upstream: bool,
    /// `TRANSPORT_PUSH_AUTO_UPSTREAM`, from `push.autoSetupRemote`. A plain `-u`
    /// does not set it, so a bare `git push -u` on a branch without an upstream
    /// still dies in `get_upstream_ref()`.
    auto_upstream: bool,
    porcelain: bool,
    repo: Option<String>,
    lease: Lease,
    /// `--force-if-includes`. Inert unless a lease resolves its expected value
    /// from a remote-tracking ref; see the option-parsing arm for why.
    force_if_includes: bool,
    /// `--receive-pack`/`--exec`, else `remote.<name>.receivepack`.
    receive_pack: Option<String>,
    recurse: Recurse,
    /// The *matching* refspec — a bare `:` on the command line, `remote.<name>.push = :`,
    /// or `push.default = matching`, which git carries as `TRANSPORT_PUSH_MATCHING`
    /// rather than as a refspec. `Some(force)` records whether it was written `+:`.
    ///
    /// It cannot be expanded before the handshake: "matching" means every local
    /// branch **the remote already has**, so the set is decided by the
    /// advertisement. `push_proto::send_pack` does the expansion.
    matching: Option<bool>,
}

/// `--recurse-submodules=<mode>` state. Ported from git's `RECURSE_SUBMODULES_*`
/// (submodule.h) as resolved by `parse_push_recurse` (submodule-config.c).
#[derive(Default, Clone, Copy, PartialEq)]
enum Recurse {
    /// `no` / `--no-recurse-submodules` — plain push, the flag is inert.
    #[default]
    Off,
    /// `check` — abort if any pushed submodule commit is missing from its remote.
    Check,
    /// `on-demand` — push the needed submodules first, then the superproject.
    OnDemand,
    /// `only` — push the submodules only, never the superproject.
    Only,
}

/// Parse a `--recurse-submodules` argument, a faithful port of git's
/// `parse_push_recurse` (submodule-config.c:498-526): a boolean-true value is
/// rejected (there is no plain "on" for pushing), boolean-false means `off`, and
/// the named modes map through directly.
///
/// `opt` is the C's first parameter, and it is the whole reason this takes one:
/// the refusal is `die("bad %s argument: %s", opt, arg)`, and the two callers
/// pass different names — `option_push_parse_recurse_submodules()` passes the
/// option's long name while `git_push_config()` (builtin/push.c:519-520) passes
/// the *config key*. Verified against git 2.55.0:
///
/// ```text
/// $ git push --recurse-submodules=bogus
/// fatal: bad recurse-submodules argument: bogus
/// $ git -c push.recurseSubmodules=bogus push
/// fatal: bad push.recursesubmodules argument: bogus
/// ```
fn parse_recurse(opt: &str, arg: &str) -> Result<Recurse> {
    match maybe_bool(arg) {
        Some(true) => crate::git_fatal!("bad {opt} argument: {arg}"),
        Some(false) => Ok(Recurse::Off),
        None => match arg {
            "on-demand" => Ok(Recurse::OnDemand),
            "check" => Ok(Recurse::Check),
            "only" => Ok(Recurse::Only),
            _ => crate::git_fatal!("bad {opt} argument: {arg}"),
        },
    }
}

/// git's `git_parse_maybe_bool`: recognized boolean spellings plus any integer
/// (non-zero is true); anything else is `None` so the caller can treat it as a
/// named value.
fn maybe_bool(v: &str) -> Option<bool> {
    match v.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Some(true),
        "false" | "no" | "off" | "" => Some(false),
        s => s.parse::<i64>().ok().map(|n| n != 0),
    }
}

/// `struct push_cas_option` (remote.h): the `--force-with-lease` entries in the
/// order they were given, plus the bare form's "lease everything else".
#[derive(Default)]
struct Lease {
    /// `cas->entry[]`: `<ref>` and its expected value, `None` for `use_tracking`
    /// (no `:<expect>` given).
    entries: Vec<(String, Option<ObjectId>)>,
    /// `cas->use_tracking_for_rest`: a bare `--force-with-lease`.
    use_tracking_for_rest: bool,
}

impl Lease {
    /// `is_empty_cas()` (remote.c:2758-2761).
    fn is_empty(&self) -> bool {
        !self.use_tracking_for_rest && self.entries.is_empty()
    }

    /// The entry `apply_cas()` settles on for `remote_ref`: the first explicit
    /// one that matches, else the bare form's (remote.c:2917-2944). `Some(None)`
    /// is a lease against the tracking ref; `None` is no lease at all.
    fn for_ref(&self, remote_ref: &str) -> Option<Option<ObjectId>> {
        match self.entries.iter().find(|(name, _)| ref_matches(name, remote_ref)) {
            Some((_, expect)) => Some(*expect),
            None => self.use_tracking_for_rest.then_some(None),
        }
    }
}

/// `parse_push_cas_option()` (remote.c:2723-2751) for one `--force-with-lease`
/// occurrence. The bare form leaves the explicit entries in place; `<ref>:` with
/// nothing after the colon expects the ref not to exist (`oidclr()`); a value
/// `repo_get_oid()` cannot resolve is an `error()` from the option callback,
/// which `parse_options()` turns into exit 129 — returned here as the message.
fn parse_lease(lease: &mut Lease, value: Option<String>) -> Result<Result<(), String>> {
    let Some(v) = value else {
        lease.use_tracking_for_rest = true;
        return Ok(Ok(()));
    };
    let entry = match v.split_once(':') {
        None => (v, None),
        Some((r, "")) => (r.to_string(), Some(ObjectId::null(gix::hash::Kind::Sha1))),
        Some((r, e)) => {
            // `repo_get_oid()` takes a full hex id as it is, whether or not the
            // object exists locally — the value leased is *the remote's* tip.
            let repo = crate::setup::discover()?;
            let id = match gix::ObjectId::from_hex(e.as_bytes()) {
                Ok(id) if e.len() == repo.object_hash().len_in_hex() => id,
                _ => match repo.rev_parse_single(e) {
                    Ok(id) => id.detach(),
                    Err(_) => return Ok(Err(format!("cannot parse expected object name '{e}'"))),
                },
            };
            (r.to_string(), Some(id))
        }
    };
    lease.entries.push(entry);
    Ok(Ok(()))
}

/// The expected old value a lease requires for `remote_ref`, or `None` when the
/// lease does not cover this ref. A missing tracking ref yields the null oid,
/// which asks the server to confirm the ref does not yet exist.
fn lease_for(
    repo: &gix::Repository,
    remote: &gix::Remote<'_>,
    lease: &Lease,
    remote_ref: &str,
) -> Option<ObjectId> {
    let expect = lease.for_ref(remote_ref)?;
    Some(match expect {
        Some(id) if id.is_null() => null(repo),
        Some(id) => id,
        None => tracking_oid(repo, remote, remote_ref).unwrap_or_else(|| null(repo)),
    })
}

/// Whether the lease covering `remote_ref` takes its expected value from the
/// remote-tracking ref rather than from a value spelled on the command line —
/// git's `entry->use_tracking` / `use_tracking_for_rest`, the only case in which
/// `--force-if-includes` has any effect.
fn lease_uses_tracking(lease: &Lease, remote_ref: &str) -> bool {
    lease.for_ref(remote_ref) == Some(None)
}

/// The null object id for the repository's hash.
fn null(repo: &gix::Repository) -> ObjectId {
    ObjectId::null(repo.object_hash())
}

/// The current value of the local remote-tracking ref for `remote_ref`.
fn tracking_oid(
    repo: &gix::Repository,
    remote: &gix::Remote<'_>,
    remote_ref: &str,
) -> Option<ObjectId> {
    let tracking = tracking_ref_for(remote, remote_ref)?;
    repo.find_reference(tracking.as_str())
        .ok()?
        .try_id()
        .map(|id| id.detach())
}

/// Whether a lease's `<ref>` names the same ref as `remote_ref`, comparing both
/// the full and the shortened (`refs/heads/` / `refs/tags/`) forms.
fn ref_matches(lease_ref: &str, remote_ref: &str) -> bool {
    lease_ref == remote_ref || lease_ref == short_ref(remote_ref)
}

/// A `(local branch short name, remote ref)` pair recorded for `--set-upstream`.
type Upstream = (String, String);

/// Turn the flags and refspecs into concrete ref updates, plus the upstream pairs
/// `-u` records. Covers `--all`, `--tags`, `--delete`, explicit refspecs, and the
/// default current-branch push.
fn build_requests(
    repo: &gix::Repository,
    f: &Flags,
    specs: &[String],
) -> Result<(Vec<Request>, Vec<Upstream>)> {
    let mut requests = Vec::new();
    let mut upstreams = Vec::new();

    // `--mirror` pushes EVERY ref under `refs/` — branches, tags, remote-tracking
    // refs, notes — each forced, each to its own name. The deletion half (remote
    // refs this repository no longer has) is synthesized in the wire layer, which
    // is the only place the advertisement exists.
    if f.mirror && specs.is_empty() {
        for r in repo.references()?.all()? {
            let mut r = r.map_err(|e| anyhow!("{e}"))?;
            let name = r.name().as_bstr().to_str().map_err(|e| anyhow!("{e}"))?.to_string();
            // Only real refs under refs/ travel: HEAD and other root refs are not
            // part of the mirror set.
            let Some(tail) = name.strip_prefix("refs/") else { continue };
            // `update()` on the receiving end refuses a name whose part after
            // `refs/` is not a valid refname (`check_refname_format(name + 5, 0)`,
            // receive-pack.c:1096) — a one-level name such as `refs/stash` is a
            // "funny refname" there. git's matching pass leaves such a ref out
            // rather than pushing it to be rejected, so `--mirror` does not carry
            // `refs/stash`.
            if !super::check_ref_format::check_refname_format(tail.as_bytes(), 0) {
                continue;
            }
            // A symbolic ref (`refs/remotes/<remote>/HEAD`, which a clone writes)
            // is mirrored as the object it resolves to; `try_id()` alone would skip
            // it, since a symref holds no id of its own.
            if let Some(id) = r.try_id().map(|id| id.detach()).or_else(|| {
                r.peel_to_id().ok().map(|id| id.detach())
            }) {
                requests.push(Request {
                    src: Some(name.clone()),
                    name,
                    new: id,
                    force: true,
                    expected: None,
                    only_if_absent: false, check_reachable: None, explicit_delete: false, unqualified_dst: None, explicit: false,
                });
            }
        }
        return Ok((requests, upstreams));
    }

    if f.all {
        for r in repo.references()?.local_branches()? {
            let r = r.map_err(|e| anyhow!("{e}"))?;
            let name = r.name().as_bstr().to_str().map_err(|e| anyhow!("{e}"))?.to_string();
            if let Some(id) = r.try_id() {
                let short = short_ref(&name).to_string();
                requests.push(Request { src: Some(name.clone()), name: name.clone(), new: id.detach(), force: f.force, expected: None, only_if_absent: false, check_reachable: None, explicit_delete: false, unqualified_dst: None, explicit: false });
                upstreams.push((short, name));
            }
        }
        return Ok((requests, upstreams));
    }

    // `--tags` ADDS every tag to whatever was asked for: git documents it as "all
    // refs under refs/tags are pushed, in addition to refspecs explicitly listed
    // on the command line". Refusing the combination broke the ordinary release
    // command, `git push origin main --tags`, which stock git accepts. (`--all`
    // above is different: git really does reject it alongside a refspec.)
    let mut tag_requests: Vec<Request> = Vec::new();
    if f.tags {
        for r in repo.references()?.tags()? {
            let r = r.map_err(|e| anyhow!("{e}"))?;
            let name = r.name().as_bstr().to_str().map_err(|e| anyhow!("{e}"))?.to_string();
            // The ref's OWN target, never the peeled commit: for an annotated tag
            // that is the tag object, and pushing the peeled commit instead would
            // publish a LIGHTWEIGHT tag under an annotated tag's name — the
            // message, tagger and signature silently dropped, and every later
            // fetch reporting "would clobber existing tag" because the two sides
            // now name different objects.
            if let Some(id) = r.try_id() {
                tag_requests.push(Request { src: Some(name.clone()), name, new: id.detach(), force: f.force, expected: None, only_if_absent: false, check_reachable: None, explicit_delete: false, unqualified_dst: None, explicit: false });
            }
        }
        // Only `--tags` on its own is complete here; with refspecs alongside, the
        // named refs still have to be resolved below and pushed with the tags.
        if specs.is_empty() {
            requests.append(&mut tag_requests);
            return Ok((requests, upstreams));
        }
    }

    if f.delete {
        for spec in specs {
            // ```c
            // } else if (deleterefs) {
            //         char *delref;
            //         if (strchr(ref, ':') || !*ref)
            //                 die(_("--delete only accepts plain target ref names"));
            //         delref = xstrfmt(":%s", ref);
            //         refspec_append(&rs, delref);
            // ```
            //
            // (`set_refspecs()`, builtin/push.c:80-88.) `--delete <ref>` is the
            // refspec `:<ref>` written the other way round, and it goes through the
            // same `refspec_append()` → `refspec_item_init_or_die()` as any other.
            // A `*` in `<ref>` therefore lands on the destination side of a spec
            // whose source is empty, which is not a pattern on both sides — so the
            // refusal names the colon-prefixed spelling the user never typed.
            if spec.contains('*') {
                crate::git_fatal!("invalid refspec ':{spec}'");
            }
            requests.push(Request {
                name: full_ref_name(spec),
                src: None,
                new: null(repo),
                force: f.force,
                expected: None,
                only_if_absent: false,
                check_reachable: None,
                // `match_explicit()`: a destination that matches no advertised ref
                // is turned into a new linked ref when it is `refs/`-qualified —
                // the delete then goes out and the server answers it — and is an
                // error only when it is not, because there is nothing to qualify
                // it with (remote.c:1152-1163).
                explicit_delete: !spec.starts_with("refs/"),
                unqualified_dst: None,
                explicit: true,
            });
        }
        return Ok((requests, upstreams));
    }

    // `refspec_append(&rs, "refs/tags/*")` comes ahead of `set_refspecs()`
    // (builtin/push.c:864-867), so a tag a pattern below also matches is pushed
    // through this one (`get_ref_match()` takes the first pattern, remote.c:1376-1395).
    requests.append(&mut tag_requests);

    if specs.is_empty() {
        // A matching refspec *is* the request set, and it is built from the
        // advertisement in `send_pack`. Falling back to the current branch here
        // would push one branch where git pushes every matching one.
        if f.matching.is_none() {
            let (req, up) = current_branch_request(repo, f.force)?;
            requests.push(req);
            upstreams.push(up);
        }
    } else {
        // `get_local_heads()` once, not once per refspec: `count_refspec_match()`
        // is asked the same question of the same ref list for every explicit
        // source, and a repository with many refs would otherwise walk them all
        // again for each one.
        let local_refs = local_head_names(repo);
        for spec in specs {
            // `parse_refspec()` accepts `^<src>` for a push — it sets
            // `item->negative` and returns — but nothing on the push side reads
            // that flag: `match_push_refs()` has no exclusion pass, so the spec is
            // parsed, kept, and has no effect. Measured against stock 2.55.0,
            // `git push origin ^refs/heads/div +refs/heads/*:refs/heads/n/*`
            // pushes `div` and `main` alike and exits 0.
            if spec.starts_with('^') {
                continue;
            }
            // A PATTERN refspec (`refs/heads/*:refs/heads/*`) expands to one
            // update per matching local ref, with the matched tail substituted
            // into the destination — git's `match_push_refs` glob handling. This
            // is also the shape `--prune` needs to be meaningful, since only a
            // pattern covers a whole namespace.
            if spec.contains('*') {
                requests.extend(expand_pattern_refspec(repo, spec, f.force)?);
                continue;
            }
            // A destination two explicit refspecs land on is refused while the
            // refspecs are matched against the advertisement, in the wire layer
            // (`match_explicit()`, remote.c:1337-1341).
            let (req, up) = parse_refspec(repo, spec, f.force, &local_refs)?;
            requests.push(req);
            if let Some(up) = up {
                upstreams.push(up);
            }
        }
    }

    if f.follow_tags {
        append_followed_tags(repo, &mut requests)?;
    }
    Ok((requests, upstreams))
}

/// `--follow-tags` — add the **annotated** tags reachable from the refs already
/// being pushed (git: "annotated tags in `refs/tags` … pointing at commit-ish
/// that are reachable from the refs being pushed").
///
/// Two filters, both of them git's:
///   * annotated only — a lightweight tag is a ref straight to a commit and is
///     never followed; the ref must resolve to a *tag object*.
///   * reachable only — the tag's peeled commit has to be an ancestor of (or
///     equal to) one of the tips this push already carries, so tagging an
///     unrelated branch does not smuggle it along.
///
/// Deletions are excluded: `--follow-tags` with `--delete` would be adding refs
/// to a removal, which git does not do either.
///
/// The "missing from the remote" half is enforced one layer down: each followed
/// tag is marked `only_if_absent`, and `push_proto::send_pack` drops it once the
/// ref advertisement (which only it has read by then) shows the remote already
/// carries that tag. Sending them anyway would turn a differing remote tag into
/// a non-fast-forward rejection and fail an otherwise clean push.
fn append_followed_tags(repo: &gix::Repository, requests: &mut Vec<Request>) -> Result<()> {
    let tips: Vec<ObjectId> = requests.iter().filter(|r| !r.new.is_null()).map(|r| r.new).collect();
    if tips.is_empty() {
        return Ok(());
    }
    let already: std::collections::HashSet<String> =
        requests.iter().map(|r| r.name.clone()).collect();

    for r in repo.references()?.tags()? {
        let mut r = r.map_err(|e| anyhow!("{e}"))?;
        let name = r.name().as_bstr().to_str().map_err(|e| anyhow!("{e}"))?.to_string();
        if already.contains(&name) {
            continue;
        }
        // Annotated means the ref's own target is a tag object; peeling it yields
        // the commit the tag names. BOTH ids matter and they are not
        // interchangeable: reachability is asked of the peeled commit, but what
        // gets pushed is the tag object itself. Pushing the peeled id would put a
        // lightweight tag on the remote under an annotated tag's name.
        let tag_object = match r.try_id() {
            Some(id) => id.detach(),
            None => continue,
        };
        let is_annotated = repo
            .find_object(tag_object)
            .map(|o| o.kind == gix::object::Kind::Tag)
            .unwrap_or(false);
        if !is_annotated {
            continue;
        }
        let Ok(peeled) = r.peel_to_id() else { continue };
        let peeled = peeled.detach();
        if tips.iter().any(|tip| reachable(repo, peeled, *tip)) {
            // Never forced: a followed tag is an addition, and git refuses to
            // clobber a differing remote tag here just as it does for `--tags`.
            requests.push(Request { src: Some(name.clone()), name, new: tag_object, force: false, expected: None, only_if_absent: true, check_reachable: None, explicit_delete: false, unqualified_dst: None, explicit: false });
        }
    }
    Ok(())
}

/// Turn one `<refspec>` into a ref update (and its `-u` upstream pair, when the
/// source is a local branch). Handles a leading `+` (force), `src:dst`, bare `src`,
/// and `:dst` (delete).
fn parse_refspec(
    repo: &gix::Repository,
    spec: &str,
    force: bool,
    local_refs: &[String],
) -> Result<(Request, Option<Upstream>)> {
    let (spec, force) = match spec.strip_prefix('+') {
        Some(rest) => (rest, true),
        None => (spec, force),
    };
    // `rhs = strrchr(lhs, ':')` (refspec.c:37): the *last* colon splits the
    // refspec, so `main:f:refs/heads/x` pushes the blob `main:f`.
    let (src, dst_spec) = match spec.rsplit_once(':') {
        Some((s, d)) => (s, Some(d)),
        None => (spec, None),
    };
    // `parse_refspec()` (refspec.c) rewrites a bare `@` source as `HEAD` while it
    // parses, before anything looks at the text:
    //
    // ```c
    // if (!strcmp(item->src, "@"))
    //         item->src = xstrdup("HEAD");
    // ```
    //
    // So `push origin @:refs/heads/x` reports `HEAD -> x`, not `@ -> x`, and
    // `--set-upstream` follows the symref from `HEAD` rather than failing to
    // resolve `@` as a ref name.
    let src = if src == "@" { "HEAD" } else { src };

    // `count_refspec_match()` runs before anything is resolved, and more than one
    // match is refused rather than disambiguated — see [`SrcRefspecAmbiguous`].
    // A source that matches exactly one ref, or none at all, falls through to the
    // resolution below (the `case 0` object-name fallback included).
    let matched_src = if src.is_empty() {
        None
    } else {
        match crate::refname::count_refspec_match(src, local_refs) {
            (n, _) if n > 1 => {
                return Err(anyhow::Error::new(SrcRefspecAmbiguous(src.to_string())))
            }
            (1, matched) => matched.cloned(),
            _ => None,
        }
    };

    // ```c
    // if (match_explicit_lhs(src, rs, &matched_src, &allocated_src) < 0)
    //         return -1;
    //
    // if (!dst_value) {
    //         int flag;
    //
    //         dst_value = refs_resolve_ref_unsafe(..., matched_src->name,
    //                                             RESOLVE_REF_READING, NULL, &flag);
    //         if (!dst_value || ...)
    //                 die(_("%s cannot be resolved to branch"), matched_src->name);
    // }
    // ```
    //
    // (`match_explicit()`, remote.c.) The destination for a bare `<src>` is
    // resolved from the *matched ref's own name*, and the `die()` sits above
    // everything that reads an object — so a ref that matched by name but cannot
    // be read is a `fatal:` at 128, not the `error()` at 1 that a source naming
    // no ref at all gets. `match_explicit_lhs()` never resolves anything itself;
    // it matches names and copies the oid `for_each_ref()` already handed it.
    //
    // Only the bare form is checked, because only the bare form takes that
    // branch: git computes an explicit `<src>:<dst>` destination from the
    // refspec text and never resolves the source for it.
    if matches!(dst_spec, None | Some("")) {
        if let Some(name) = &matched_src {
            if repo.find_reference(name.as_str()).is_err() {
                crate::git_fatal!("{name} cannot be resolved to branch");
            }
        }
    }

    let new = if src.is_empty() {
        null(repo) // `:dst` deletes the remote ref.
    } else if let Some(id) = matched_src.is_none().then(|| crate::objname::full_hex(repo, src)).flatten() {
        // `try_explicit_object_name()` asks `repo_get_oid()`, whose
        // `get_oid_basic()` takes a full-length hex as it is, without asking the
        // object store (remote.c:1141, object-name.c): an absent object is pushed
        // under its own name and fails later, in the destination match or in
        // `pack-objects`.
        id
    } else {
        repo.rev_parse_single(src)
            .map_err(|_| anyhow::Error::new(SrcRefspecMissing(src.to_string())))?
            .detach()
    };

    // The source's full local ref name, resolved with git's DWIM precedence (tags
    // before heads), so the destination lands in the right namespace: `git push
    // origin v0.1.0` on a tag pushes `refs/tags/v0.1.0`, not `refs/heads/v0.1.0`.
    let src_full = if src.is_empty() { None } else { resolve_src_full(repo, src) };

    let dst_full = match dst_spec {
        // Bare `src` (or `src:`): `match_explicit()` resolves the destination as
        // `refs_resolve_ref_unsafe(matched_src->name)` — the *resolved* name, so
        // a symbolic source such as `HEAD` pushes the branch it points at. A tag
        // stays a tag, a branch stays a branch.
        None | Some("") => resolve_bare_dst(repo, src_full.as_deref().unwrap_or(src))?,
        // A fully-qualified destination is used verbatim.
        Some(d) if d.starts_with("refs/") => d.to_string(),
        // A short explicit destination is prefixed by the source ref's kind, exactly
        // as git's `guess_ref` does (tag → refs/tags/, otherwise refs/heads/).
        Some(d) => match &src_full {
            Some(sf) if sf.starts_with("refs/tags/") => format!("refs/tags/{d}"),
            _ => full_ref_name(d),
        },
    };

    // `transport.c::set_upstreams` decides this, and it is stricter than "the
    // source is a branch":
    //
    // ```c
    // localname = ref->peer_ref->name;
    // tmp = refs_resolve_ref_unsafe(…, localname, RESOLVE_REF_READING, NULL, &flag);
    // if (tmp && flag & REF_ISSYMREF && starts_with(tmp, "refs/heads/"))
    //         localname = tmp;
    // if (!localname || !starts_with(localname, "refs/heads/")) continue;
    // if (!remotename || !starts_with(remotename, "refs/heads/")) continue;
    // install_branch_config(flag, localname + 11, transport->remote->name, remotename);
    // ```
    //
    // Two things follow that the previous shape got wrong. A SYMBOLIC source is
    // followed — which is the whole point of the comment "mainly for HEAD", and
    // the reason `push -u . HEAD:refs/heads/tracked` configures `main` rather
    // than recording nothing. And the recorded branch is `localname + 11`, the
    // full ref minus `refs/heads/`, not the text the user typed: `push -u origin
    // refs/heads/main` writes `branch.main.*`, never `branch.refs/heads/main.*`.
    // The destination must be a branch too, so a tag push records nothing.
    //
    // `ref->peer_ref->name` is the MATCHED local ref's full name when the source
    // named a ref, and the literal text otherwise — `try_explicit_object_name`
    // allocates the ref under the name as written (remote.c:1127), which is why
    // `HEAD` arrives here unresolved and needs the symref step at all.
    let peer_name = src_full.clone().unwrap_or_else(|| src.to_string());
    let local_full = symref_branch_target(repo, &peer_name).unwrap_or(peer_name);
    let upstream = match local_full.strip_prefix("refs/heads/") {
        Some(short) if dst_full.starts_with("refs/heads/") => {
            Some((short.to_string(), dst_full.clone()))
        }
        _ => None,
    };
    Ok((
        Request {
            name: dst_full,
            // `ref->peer_ref`: the local ref the update reads from. A `:dst`
            // deletion has none, which is why git prints it with no source.
            // `match_explicit_lhs()` also accepts a `<src>` that is not a ref at
            // all — a raw object name, or `HEAD` — and `matched_src->name` is
            // then the text the user wrote, which is what the report shows.
            src: src_full.or_else(|| (!src.is_empty()).then(|| src.to_string())),
            new,
            force,
            expected: None,
            only_if_absent: false,
            check_reachable: None,
            // `:<dst>` is `--delete <dst>` written the other way round
            // (git-push(1): "--delete … is the same as prefixing the refname with
            // a colon"), and both take the same `match_explicit()` branch: an
            // unadvertised destination is an error when it is unqualified and a
            // blind delete when it is `refs/`-qualified.
            explicit_delete: src.is_empty()
                && !dst_spec.is_some_and(|d| d.starts_with("refs/")),
            // `match_explicit()` places an explicit destination outside `refs/` against
            // the advertisement, and `guess_ref()` reads `matched_src->name` when it
            // finds nothing there (remote.c:1302-1331); `dst_full` above is only the
            // name a destination-less caller sees.
            unqualified_dst: match dst_spec {
                Some(d) if !src.is_empty() && !d.is_empty() && !d.starts_with("refs/") => {
                    Some(push_proto::UnqualifiedDst {
                        dst: d.to_owned(),
                        src_name: matched_src.clone().unwrap_or_else(|| src.to_owned()),
                    })
                }
                _ => None,
            },
            explicit: true,
        },
        upstream,
    ))
}

/// The destination for a refspec written without one, as `match_explicit()`
/// computes it:
///
/// ```c
/// dst_value = refs_resolve_ref_unsafe(..., matched_src->name,
///                                     RESOLVE_REF_READING, NULL, &flag);
/// if (!dst_value ||
///     ((flag & REF_ISSYMREF) && !starts_with(dst_value, "refs/heads/")))
///         die(_("%s cannot be resolved to branch"), matched_src->name);
/// ```
///
/// The name is resolved *through* symrefs, so `git push . HEAD` updates the
/// branch HEAD points at rather than creating a ref literally named
/// `refs/heads/HEAD` — which shadows HEAD itself and leaves the repository with
/// an ambiguous `HEAD`. A symref that lands outside `refs/heads/` (a detached
/// HEAD resolves to no ref at all) is fatal.
fn resolve_bare_dst(repo: &gix::Repository, name: &str) -> Result<String> {
    let Ok(mut reference) = repo.find_reference(name) else {
        // Not a ref at all — a raw object name. git's `resolve_ref_unsafe`
        // returns NULL for it and dies.
        crate::git_fatal!("{name} cannot be resolved to branch");
    };
    let symbolic = matches!(reference.target(), gix::refs::TargetRef::Symbolic(_));
    while let Some(Ok(next)) = reference.follow() {
        reference = next;
    }
    let resolved = reference.name().as_bstr().to_str()?.to_string();
    if symbolic && !resolved.starts_with("refs/heads/") {
        crate::git_fatal!("{name} cannot be resolved to branch");
    }
    Ok(resolved)
}

/// A refspec source that names no local ref, which git reports as an `error()` and turns
/// into a failed push rather than a `fatal:` — carried as its own type so the caller can
/// tell it apart from the errors that really are fatal.
#[derive(Debug)]
struct SrcRefspecMissing(String);

impl std::fmt::Display for SrcRefspecMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "src refspec {} does not match any", self.0)
    }
}

impl std::error::Error for SrcRefspecMissing {}

/// A refspec source that names more than one local ref — `match_explicit()`'s
/// `default:` arm, which is an `error()` and a failed push just like
/// [`SrcRefspecMissing`], with its own message:
///
/// ```c
/// switch (count_refspec_match(rs->src, src, &matched_src)) {
/// case 1:
///         break;
/// case 0:
///         /* The source could be in the get_sha1() format
///          * not a reference name.  :dst is IOW to delete dst.
///          */
///         if (try_explicit_object_name(rs->src, &matched_src) < 0)
///                 return error(_("src refspec %s does not match any"), rs->src);
///         [...]
/// default:
///         return error(_("src refspec %s matches more than one"), rs->src);
/// }
/// ```
///
/// (`match_explicit()`, remote.c:1121-1136.) Note where the object-name fallback
/// sits: only under `case 0`. A name that matches two refs is refused outright and
/// never re-read as a rev, which is why `git push . top:refs/heads/x` fails on a
/// repository holding `refs/top`, `refs/heads/top` and `refs/tags/top` even though
/// `rev-parse top` answers happily.
#[derive(Debug)]
struct SrcRefspecAmbiguous(String);

impl std::fmt::Display for SrcRefspecAmbiguous {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "src refspec {} matches more than one", self.0)
    }
}

impl std::error::Error for SrcRefspecAmbiguous {}

/// `get_local_heads()`'s candidate set: the name of every ref under `refs/`
/// whose name is well formed, in iteration order.
///
/// ```c
/// static int one_local_ref(const char *refname, [...] const struct object_id *oid, [...])
/// {
///         /* we already know it starts with refs/ to get here */
///         if (check_refname_format(refname + 5, 0))
///                 return 0;
///         ref = alloc_ref(refname);
///         oidcpy(&ref->new_oid, oid);
/// ```
///
/// (remote.c.) The filter is on the *name* and nothing else, and
/// `refs_for_each_ref()` hands the callback a ref it could not decode with
/// `REF_ISBROKEN` set rather than dropping it — only `ref-filter.c` drops those,
/// which is why `for-each-ref` prints `warning: ignoring broken ref` where
/// `push` does not. So a ref file this repository cannot read is still a
/// *candidate* here, and `count_refspec_match()` matches it by name.
///
/// That distinction is the whole reason this does not use
/// `crate::refname::all_ref_names()`, which drops a ref the store cannot
/// instantiate: dropping it turned `git push origin main` on a repository whose
/// `extensions.objectFormat` says `sha256` while its loose refs still hold
/// 40-hex ids into `error: src refspec main does not match any` at exit 1, where
/// stock 2.55.0 matches the ref, fails to *resolve* it, and is
/// `fatal: refs/heads/main cannot be resolved to branch` at exit 128 — see
/// [`resolve_bare_dst`] for the second half.
/// `parse_refspec(item, refspec, 0)` (refspec.c:21-160), the push direction,
/// reduced to its verdict: `false` is the `return 0` that
/// `refspec_item_init_or_die()` turns into `invalid refspec '<spec>'`.
///
/// `hex_len` is `the_hash_algo->hexsz`, which only a negative refspec reads: an
/// exact object name cannot be excluded.
pub(super) fn push_refspec_is_valid(spec: &str, hex_len: usize) -> bool {
    use super::check_ref_format::{check_refname_format, ALLOW_ONELEVEL, REFSPEC_PATTERN};

    let (lhs, negative) = match spec.as_bytes().first() {
        Some(b'+') => (&spec[1..], false),
        Some(b'^') => (&spec[1..], true),
        _ => (spec, false),
    };
    let colon = lhs.rfind(':');
    // Negative refspecs only have one side.
    if negative && colon.is_some() {
        return false;
    }
    // `:` (or `+:`) on its own is the matching refspec.
    if colon == Some(0) && lhs.len() == 1 {
        return true;
    }
    let dst = colon.map(|at| &lhs[at + 1..]);
    let mut is_glob = dst.is_some_and(|d| d.contains('*'));
    let src = &lhs[..colon.unwrap_or(lhs.len())];
    if src.contains('*') {
        if colon.is_some() && !is_glob {
            return false;
        }
        is_glob = true;
    } else if colon.is_some() && is_glob {
        return false;
    }
    let src = if src == "@" { "HEAD" } else { src };
    let flags = ALLOW_ONELEVEL | if is_glob { REFSPEC_PATTERN } else { 0 };
    let valid = |name: &str| check_refname_format(name.as_bytes(), flags);

    if negative {
        let exact_oid = src.len() == hex_len && src.bytes().all(|b| b.is_ascii_hexdigit());
        return !src.is_empty() && !exact_oid && valid(src);
    }
    // LHS: empty deletes, a wildcard must look like a ref, anything else is an
    // object name nobody validates yet.
    if !src.is_empty() && is_glob && !valid(src) {
        return false;
    }
    // RHS: missing means the source must look like a ref, empty is refused.
    match dst {
        None => valid(src),
        Some("") => false,
        Some(dst) => valid(dst),
    }
}

/// `check_push_refs()` (remote.c:1572-1587): `match_explicit_lhs()` for every
/// refspec that is neither a pattern, the matching refspec nor a negative one,
/// reporting each failure as its own `error()` and answering whether all of
/// them matched.
///
/// `match_explicit_lhs()` (remote.c:1204-1227) accepts exactly one matching
/// local ref, falls back to `try_explicit_object_name()` for none — where an
/// empty source is a deletion and anything `get_oid()` resolves is an object —
/// and refuses more than one.
fn check_push_refs(repo: &gix::Repository, specs: &[String]) -> bool {
    let local_refs = local_head_names(repo);
    let mut all_matched = true;
    for spec in specs {
        let body = spec.strip_prefix('+').unwrap_or(spec);
        if spec.starts_with('^') || body == ":" || body.contains('*') {
            continue;
        }
        let src = body.rfind(':').map_or(body, |at| &body[..at]);
        let src = if src == "@" { "HEAD" } else { src };
        if src.is_empty() {
            continue;
        }
        match crate::refname::count_refspec_match(src, &local_refs) {
            (1, _) => {}
            // `repo_get_oid()` takes a full-length hex without asking the object
            // store (`get_oid_basic()`, object-name.c).
            (0, _) if crate::objname::full_hex(repo, src).is_some() || repo.rev_parse_single(src).is_ok() => {}
            (0, _) => {
                eprintln!("error: {}", SrcRefspecMissing(src.to_string()));
                all_matched = false;
            }
            _ => {
                eprintln!("error: {}", SrcRefspecAmbiguous(src.to_string()));
                all_matched = false;
            }
        }
    }
    all_matched
}

pub(super) fn local_head_names(repo: &gix::Repository) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(platform) = repo.references() else {
        return out;
    };
    let Ok(iter) = platform.all() else {
        return out;
    };
    for reference in iter {
        let name = match reference {
            Ok(reference) => reference.name().as_bstr().to_str_lossy().into_owned(),
            // The name is the one thing a decode failure still carries, and it is
            // spelled relative to the git directory — i.e. exactly the full ref
            // name git's iterator would have reported.
            Err(e) => match e.downcast_ref::<gix::refs::file::iter::loose_then_packed::Error>() {
                Some(gix::refs::file::iter::loose_then_packed::Error::ReferenceCreation {
                    relative_path,
                    ..
                }) => relative_path.to_string_lossy().into_owned(),
                _ => continue,
            },
        };
        let Some(rest) = name.strip_prefix("refs/") else {
            continue;
        };
        if gix::validate::reference::name(rest.into()).is_err() {
            continue;
        }
        out.push(name);
    }
    out
}

/// Every `refs/heads/` ref and the object it points at — `get_ref_match()`'s
/// candidate set for a matching refspec.
///
/// A symbolic branch is skipped: `try_id()` is `None` for it, and there is no
/// branch to push under that name anyway.
pub(super) fn local_branch_tips(repo: &gix::Repository) -> Vec<(String, ObjectId)> {
    let Ok(platform) = repo.references() else { return Vec::new() };
    let Ok(iter) = platform.local_branches() else { return Vec::new() };
    iter.filter_map(Result::ok)
        .filter_map(|reference| {
            let name = reference.name().as_bstr().to_str().ok()?.to_string();
            Some((name, reference.try_id()?.detach()))
        })
        .collect()
}

/// `remote.<name>.push`, the refspecs a bare `git push <name>` uses in place of the
/// `push.default` machinery (builtin/push.c:432-433).
fn configured_push_refspecs(repo: &gix::Repository, name: &str) -> Vec<String> {
    let mut specs = crate::config::multi_values(repo, &format!("remote.{name}.push"));
    // A remote with no configured URL may come from a legacy `remotes/` or
    // `branches/` file, whose `Push:` refspecs are appended (remote.c:808-815).
    if crate::config::multi_values(repo, &format!("remote.{name}.url")).is_empty() {
        if let Some(legacy) = crate::remote_legacy::lookup(repo, name.into()) {
            specs.extend(legacy.push.iter().map(|s| s.to_string()));
        }
    }
    specs
}

/// `setup_default_push_refspecs()` (builtin/push.c:229-287): what a bare `git push` pushes
/// when the remote configures no `push` refspec of its own.
///
/// Returns the single `<src>:<dst>` refspec git appends, or the exit code of one of the
/// `die()`s along the way. `matching` comes back as the refspec `:`, which the caller
/// turns into the flag git sets for it — the advertisement it needs to pair branches up
/// is only there once the handshake has run.
fn default_push_refspec(
    repo: &gix::Repository,
    remote_name: &str,
    f: &mut Flags,
) -> Result<std::result::Result<Vec<String>, ExitCode>> {
    let snap = repo.config_snapshot();
    let push_default = snap
        .string("push.default")
        .map(|v| v.to_string())
        .unwrap_or_else(|| "simple".to_string());

    if push_default == "nothing" {
        eprintln!(
            "fatal: You didn't specify any refspecs to push, and push.default is \"nothing\"."
        );
        return Ok(Err(ExitCode::from(128)));
    }
    // ```c
    // case PUSH_DEFAULT_MATCHING:
    //         *flags |= TRANSPORT_PUSH_MATCHING;
    //         return;
    // ```
    //
    // (`setup_default_push_refspecs()`, builtin/push.c.) git sets the flag rather
    // than appending a refspec; returning the spelling that carries the same
    // meaning — `:` — lets the one place that recognises it handle both spellings.
    if push_default == "matching" {
        return Ok(Ok(vec![":".to_string()]));
    }

    let Some(branch) = repo.head()?.referent_name().map(|n| n.shorten().to_string()) else {
        // `message_detached_head_die` (builtin/push.c:189-194).
        eprintln!(
            "fatal: You are not currently on a branch.\n\
             To push the history leading to the current (detached HEAD)\n\
             state now, use\n\n    git push {remote_name} HEAD:<name-of-remote-branch>\n"
        );
        return Ok(Err(ExitCode::from(128)));
    };
    let refname = format!("refs/heads/{branch}");

    // `same_remote = !strcmp(remote->name, remote_for_branch(branch, NULL))`: whether this
    // push is going to the branch's own remote. `remote->name` is the name as given even
    // when no remote is configured under it (`make_remote()`, remote.c:807), so
    // `git push origin` without a remote `origin` is still the branch's own remote.
    // `remote_for_branch()` is the *fetch* side's answer: `remote.pushDefault` and
    // `branch.<name>.pushRemote` play no part in it.
    let mut made: Vec<&str> = vec![remote_name];
    made.extend(f.looked_up.iter().map(String::as_str));
    let branch_remote = remote_for_branch(repo, Some(&branch), &made);
    let same_remote = remote_name == branch_remote;

    // `get_upstream_ref()` (builtin/push.c:196-227). Only `push.autoSetupRemote`'s
    // `TRANSPORT_PUSH_AUTO_UPSTREAM` lets a branch without `branch.<name>.merge` through,
    // pushing to its own name; `-u` alone does not, so `git push -u` on such a branch
    // dies here like a plain `git push`. A merge value without `branch.<name>.remote`
    // is no upstream either, and more than one is refused.
    // `multi_values`, not the snapshot's plain reader: see `configured_push_refspecs`.
    let merges = crate::config::multi_values(repo, &format!("branch.{branch}.merge"));
    let has_remote = snap.string(format!("branch.{branch}.remote").as_str()).is_some();
    let auto_upstream = f.auto_upstream;
    let upstream = || -> std::result::Result<String, ExitCode> {
        if merges.is_empty() && auto_upstream {
            return Ok(refname.clone());
        }
        if merges.is_empty() || !has_remote {
            let advice = match auto_upstream {
                true => "",
                false => "\nTo have this happen automatically for branches without a tracking\n\
                          upstream, see 'push.autoSetupRemote' in 'git help config'.\n",
            };
            eprintln!(
                "fatal: The current branch {branch} has no upstream branch.\n\
                 To push the current branch and set the remote as upstream, use\n\n    \
git push --set-upstream {remote_name} {branch}\n{advice}"
            );
            return Err(ExitCode::from(128));
        }
        if merges.len() != 1 {
            eprintln!(
                "fatal: The current branch {branch} has multiple upstream branches, refusing to push."
            );
            return Err(ExitCode::from(128));
        }
        Ok(merges[0].clone())
    };

    let dst = match push_default.as_str() {
        "current" => refname.clone(),
        "upstream" | "tracking" => {
            if !same_remote {
                eprintln!(
                    "fatal: You are pushing to remote '{remote_name}', which is not the upstream of\n\
                     your current branch '{branch}', without telling me what to push\n\
                     to update which remote branch."
                );
                return Ok(Err(ExitCode::from(128)));
            }
            match upstream() {
                Ok(dst) => dst,
                Err(code) => return Ok(Err(code)),
            }
        }
        // `simple` and the unspecified default: the branch pushes to its own name, and the
        // upstream only has to *agree* with that name when this is the branch's own remote.
        _ => {
            if same_remote {
                match upstream() {
                    Ok(dst) if dst != refname => {
                        return Ok(Err(die_push_simple(repo, &branch, remote_name, &dst)));
                    }
                    Ok(_) => {}
                    Err(code) => return Ok(Err(code)),
                }
            }
            refname.clone()
        }
    };

    // builtin/push.c:279-284: a default push under `push.autoSetupRemote` whose branch has
    // no upstream records one once it lands, with `simple`, `upstream` and `current` alike.
    if auto_upstream && merges.is_empty() {
        f.set_upstream = true;
    }

    Ok(Ok(vec![format!("{refname}:{dst}")]))
}

/// `die_push_simple()` (builtin/push.c:135-181): the upstream of the current branch is a
/// differently-named branch, so `simple` refuses rather than guess which one was meant.
///
/// Two advice paragraphs close the message: the `push.default` one unless that key is
/// set at all (`PUSH_DEFAULT_UNSPECIFIED`, :152-155), and the `branch.autoSetupMerge`
/// one unless it is `simple` (`cfg->branch_track != BRANCH_TRACK_SIMPLE`, :156-161).
fn die_push_simple(
    repo: &gix::Repository,
    branch: &str,
    remote_name: &str,
    upstream: &str,
) -> ExitCode {
    let short = upstream.strip_prefix("refs/heads/").unwrap_or(upstream);
    let pushdefault_maybe = match repo.config_snapshot().string("push.default") {
        None => "\nTo choose either option permanently, see push.default in 'git help config'.\n",
        Some(_) => "",
    };
    let automergesimple_maybe = match super::branch::config_branch_track(repo) {
        super::branch::Track::Simple => "",
        _ => "\nTo avoid automatically configuring an upstream branch when its name\n\
              won't match the local branch, see option 'simple' of branch.autoSetupMerge\n\
              in 'git help config'.\n",
    };
    eprintln!(
        "fatal: The upstream branch of your current branch does not match\n\
         the name of your current branch.  To push to the upstream branch\n\
         on the remote, use\n\n    git push {remote_name} HEAD:{short}\n\n\
         To push to the branch of the same name on the remote, use\n\n    \
git push {remote_name} HEAD\n{pushdefault_maybe}{automergesimple_maybe}"
    );
    ExitCode::from(128)
}

/// The update for a bare `git push`: the current branch to a same-named remote
/// branch. Rejects a detached HEAD and an unborn branch exactly as git does.
fn current_branch_request(repo: &gix::Repository, force: bool) -> Result<(Request, Upstream)> {
    let head = repo.head()?;
    let branch = head
        .referent_name()
        .ok_or_else(|| anyhow!("You are not currently on a branch."))?
        .shorten()
        .to_string();
    let new = repo
        .head_id()
        .map_err(|_| anyhow::Error::new(SrcRefspecMissing(branch.clone())))?
        .detach();
    let name = format!("refs/heads/{branch}");
    Ok((
        Request {
            src: Some(name.clone()),
            name: name.clone(),
            new,
            force,
            expected: None,
            only_if_absent: false, check_reachable: None, explicit_delete: false, unqualified_dst: None, explicit: true,
        },
        (branch, name),
    ))
}

/// Expand a short ref name to its full form. A name that already starts with
/// `refs/` is kept; anything else is treated as a branch.
fn full_ref_name(name: &str) -> String {
    if name.starts_with("refs/") {
        name.to_string()
    } else {
        format!("refs/heads/{name}")
    }
}

/// Resolve a (possibly short) push source name to its full local ref name, using
/// git's DWIM precedence — `refs/<name>`, then `refs/tags/<name>`, then
/// `refs/heads/<name>`, then `refs/remotes/<name>` (git's `ref_rev_parse_rules`
/// order, tags before heads). So `git push origin v0.1.0` finds the tag
/// `refs/tags/v0.1.0` before a same-named branch, and the destination mirrors it.
/// A name already starting with `refs/` is looked up directly. `None` if no local
/// ref matches (the caller falls back to treating it as a branch). The bare-name
/// (`HEAD`) rule is intentionally omitted so `push HEAD` keeps its branch fallback.
fn resolve_src_full(repo: &gix::Repository, name: &str) -> Option<String> {
    let full = |candidate: &str| {
        repo.find_reference(candidate)
            .ok()
            .and_then(|r| r.name().as_bstr().to_str().ok().map(str::to_string))
    };
    if name.starts_with("refs/") {
        return full(name);
    }
    [
        format!("refs/{name}"),
        format!("refs/tags/{name}"),
        format!("refs/heads/{name}"),
        format!("refs/remotes/{name}"),
    ]
    .iter()
    .find_map(|candidate| full(candidate))
}

/// `refs_resolve_ref_unsafe(name, RESOLVE_REF_READING)` restricted to the one
/// answer `set_upstreams()` acts on: the full name a SYMBOLIC `name` ultimately
/// resolves to, when that lands inside `refs/heads/`.
///
/// `None` for a direct ref (git keeps `localname` as it was), for an unresolvable
/// name, and for a symref that leaves `refs/heads/` — a detached `HEAD` has no
/// referent at all, so `git push -u . HEAD:refs/heads/x` from a detached head
/// configures nothing, exactly as git does.
fn symref_branch_target(repo: &gix::Repository, name: &str) -> Option<String> {
    let mut current = repo.find_reference(name).ok()?;
    let mut followed = false;
    // A symref chain is bounded by the ref store's own depth limit; git stops at
    // `MAXDEPTH` = 5 rather than trusting the file layout, and so does this.
    for _ in 0..5 {
        let target = match current.target() {
            gix::refs::TargetRef::Symbolic(next) => next.as_bstr().to_str().ok()?.to_string(),
            gix::refs::TargetRef::Object(_) => break,
        };
        followed = true;
        current = repo.find_reference(target.as_str()).ok()?;
    }
    if !followed {
        return None;
    }
    let resolved = current.name().as_bstr().to_str().ok()?.to_string();
    resolved.starts_with("refs/heads/").then_some(resolved)
}

/// Port of `transport.c::set_upstreams`, from the point at which the source and
/// destination have already been vetted (see [`parse_refspec`]): for every branch
/// the remote accepted, write `branch.<name>.remote`/`.merge` and print git's
/// `install_branch_config` notice.
///
/// The status filter is git's — `REF_STATUS_OK` or `REF_STATUS_UPTODATE`, never a
/// deletion. `pretend` is `--dry-run`, which reports what it would do and writes
/// nothing; `quiet` is `transport->verbose < 0`, which silences the notice but
/// not the config write. Config writes stay best-effort: a failure does not fail
/// the push.
fn record_upstreams(
    repo: &gix::Repository,
    remote_name: &str,
    outcome: &push_proto::Outcome,
    upstreams: &[Upstream],
    pretend: bool,
    quiet: bool,
) {
    for (branch, remote_ref) in upstreams {
        let accepted = outcome
            .statuses
            .iter()
            .any(|s| &s.name == remote_ref && s.result.is_ok() && !s.new.is_null());
        if !accepted {
            continue;
        }
        // `install_branch_config_multiple_remotes` shortens the tracked ref for
        // display and prefixes it with the remote's name, so a push to `.` reads
        // `./tracked` and one to `origin` reads `origin/tracked`.
        let short = remote_ref.strip_prefix("refs/heads/").unwrap_or(remote_ref);
        if pretend {
            if !quiet {
                println!("Would set upstream of '{branch}' to '{short}' of '{remote_name}'");
            }
            continue;
        }
        // `install_branch_config(flag, localname + 11, transport->remote->name, remotename)`
        // (transport.c:121-123), whose result is ignored.
        let upstream = (remote_name.to_owned(), remote_ref.to_owned(), format!("{remote_name}/{short}"));
        let _ = super::branch::install_tracking(repo, branch, &upstream, quiet);
    }
}

/// `repo_remote_for_push_tracking()` (remote.c:1916-1945): a push to a URL or
/// path rather than a remote name updates the tracking refs of the one
/// configured remote whose push URL is exactly that string, or of none when
/// two remotes share it. `None` means "the transport's own remote", which is
/// what a named remote always gets.
///
/// The URL lists are the ones `alias_all_urls()` (remote.c:605-635) leaves on
/// each configured remote — `pushurl` rewritten by `insteadOf`, or, with no
/// `pushurl`, the `pushInsteadOf` aliases of its `url`s, else those `url`s
/// rewritten by `insteadOf` (`push_url_of_remote()`, remote.c:959-962) — and,
/// for the anonymous remote, the same rules applied to the name it was given
/// (`add_url_alias()`, remote.c:100-107).
fn remote_for_push_tracking<'repo>(
    repo: &'repo gix::Repository,
    remote: &gix::Remote<'_>,
    given: &str,
) -> Option<gix::Remote<'repo>> {
    use gix::bstr::BStr;
    if remote.name().is_some() {
        return None;
    }
    let config = repo.config_snapshot();
    let file = config.plumbing();
    let alias = |url: &BStr, key: &str| super::remote_http::alias_url_by(file, url, key);
    let push_urls = |url: Vec<gix::bstr::BString>, pushurl: Vec<gix::bstr::BString>| -> Vec<gix::bstr::BString> {
        if !pushurl.is_empty() {
            return pushurl.iter().map(|u| alias(u.as_ref(), "insteadOf").unwrap_or_else(|| u.clone())).collect();
        }
        let aliased: Vec<_> = url.iter().filter_map(|u| alias(u.as_ref(), "pushInsteadOf")).collect();
        match aliased.is_empty() {
            false => aliased,
            true => url.iter().map(|u| alias(u.as_ref(), "insteadOf").unwrap_or_else(|| u.clone())).collect(),
        }
    };
    let check = push_urls(vec![given.into()], Vec::new());
    let [check] = check.as_slice() else {
        return None;
    };
    // `add_url()`/`add_pushurl()` (remote.c:75-89): an empty value clears the list.
    let values = |name: &BStr, key: &str| {
        file.strings_by("remote", Some(name), key)
            .unwrap_or_default()
            .into_iter()
            .fold(Vec::new(), |mut list, value| {
                if value.is_empty() {
                    list.clear();
                } else {
                    list.push(value);
                }
                list
            })
    };
    let mut first_match = None;
    for name in repo.remote_names() {
        let candidate = push_urls(values(name.as_ref(), "url"), values(name.as_ref(), "pushurl"));
        if !candidate.contains(check) {
            continue;
        }
        if first_match.is_some() {
            return None;
        }
        first_match = Some(name);
    }
    repo.find_remote(first_match?.as_bstr()).ok()
}

/// Advance (or delete) the local remote-tracking refs for every ref the remote
/// accepted, mapping each pushed ref through the remote's fetch refspec.
fn update_tracking_refs(
    repo: &gix::Repository,
    remote: &gix::Remote<'_>,
    outcome: &push_proto::Outcome,
    verbose: bool,
) {
    for s in &outcome.statuses {
        if s.result.is_err() {
            continue;
        }
        // `transport_update_tracking_ref` (transport.c:612-616) follows the report:
        // the tracking ref that moves is the one the SERVER named, not the one the
        // client asked for.
        let Some(tracking) = tracking_ref_for(remote, s.report_name.as_deref().unwrap_or(&s.name))
        else {
            continue;
        };
        let Ok(name) = gix::refs::FullName::try_from(tracking.as_str()) else {
            continue;
        };
        // ```c
        // if (!remote_find_tracking(remote, &rs)) {
        //         if (verbose)
        //                 fprintf(stderr, "updating local tracking ref '%s'\n", rs.dst);
        // ```
        //
        // (`update_one_tracking_ref()`, transport.c:584-586.) The notice is tied
        // to the refspec lookup succeeding, not to the ref moving, so an
        // up-to-date ref announces itself too. Untranslated in git — it is not
        // wrapped in `_()`.
        if verbose {
            eprintln!("updating local tracking ref '{tracking}'");
        }
        let change = if s.new.is_null() {
            Change::Delete {
                expected: PreviousValue::Any,
                log: RefLog::AndReference,
                message: Default::default(),
            }
        } else {
            Change::Update {
                log: LogChange {
                    mode: RefLog::AndReference,
                    force_create_reflog: false,
                    message: "update by push".into(),
                },
                expected: PreviousValue::Any,
                new: Target::Object(s.new),
            }
        };
        // `refs_update_ref()` or `refs_delete_ref()` for each reference on its own
        // (transport.c:629-637): one ref transaction, and one run of the
        // `reference-transaction` hook, per tracking ref.
        let _ = repo.edit_reference(RefEdit {
            change,
            name,
            deref: false,
        });
    }
}

/// Map a pushed remote ref name to its local remote-tracking ref via the remote's
/// fetch refspecs. Handles the wildcard form (`refs/heads/*:refs/remotes/origin/*`)
/// and exact refspecs.
fn tracking_ref_for(remote: &gix::Remote<'_>, pushed: &str) -> Option<String> {
    for spec in remote.refspecs(Direction::Fetch) {
        let spec = spec.to_ref();
        let src = spec.source()?.to_str().ok()?;
        let dst = spec.destination()?.to_str().ok()?;
        match (src.strip_suffix('*'), dst.strip_suffix('*')) {
            (Some(src_pre), Some(dst_pre)) => {
                if let Some(rest) = pushed.strip_prefix(src_pre) {
                    return Some(format!("{dst_pre}{rest}"));
                }
            }
            _ if src == pushed => return Some(dst.to_string()),
            _ => {}
        }
    }
    None
}

/// Print the human `To <url>` status block (git prints it on stderr) and return
/// the exit code: failure if the unpack failed or any ref was rejected.
fn report<'a>(
    repo: &gix::Repository,
    outcome: &'a push_proto::Outcome,
    verbose: bool,
    quiet: bool,
) -> Result<(ExitCode, bool, Option<PushFailure<'a>>)> {
    // git's two independent switches over this block: `color.transport` for the
    // per-ref summary field and `color.push` for the trailing error line. Both are
    // `auto` against stderr and neither consults `color.ui`.
    let colors = super::color::PushColors::resolve(crate::setup::discover().ok().as_ref());
    let mut any_failed = outcome.unpack.is_err();
    if let Err(reason) = &outcome.unpack {
        // `receive_status()` (`send-pack.c:160`): `error(_("remote unpack failed:
        // %s"), reader->line)`. The `remote ` is part of the sentence — the
        // status line came off the wire, not from anything local.
        eprintln!("error: remote unpack failed: {reason}");
    }

    // Refs rejected while matching against the advertisement — `--delete` of a
    // ref the remote does not have — are git's `error()` calls from
    // `match_push_refs`, printed before the transport says anything and never
    // listed in the `To <url>` block.
    for s in &outcome.statuses {
        if let (true, Err(reason)) = (s.pre_transport, &s.result) {
            eprintln!("error: {reason}");
            any_failed = true;
        }
    }
    let did_update = outcome
        .statuses
        .iter()
        .any(|s| !s.up_to_date && s.result.is_ok());
    let nothing_moved =
        !did_update && !any_failed && outcome.statuses.iter().all(|s| s.result.is_ok());

    // ```c
    // if (!quiet || err)
    //         transport_print_push_status(transport->url, remote_refs,
    //                         verbose | porcelain, porcelain,
    //                         reject_reasons);
    // ```
    //
    // (`transport_push()`, transport.c:1545-1548.) `-q` hides the whole `To
    // <url>` block, but only while the push went through: `err` is
    // `push_had_errors()`, which is set by any ref status that is neither OK,
    // UPTODATE nor NONE, and a quiet push that had a ref rejected still lists
    // what was rejected. Matcher rejections are not part of `err` — they never
    // reached the transport — and their `error:` lines above are printed
    // regardless, as git's `match_push_refs()` does.
    let wire_err = outcome.unpack.is_err()
        || outcome
            .statuses
            .iter()
            .any(|s| !s.pre_transport && s.result.is_err());
    let status_block = !quiet || wire_err;

    // Under `-v` git still prints the `To <url>` block listing each unchanged
    // ref, and only THEN the summary line; the default output is the summary
    // alone.
    //
    // ```c
    // else if (!quiet && !ret && !transport_refs_pushed(remote_refs))
    //         fprintf(stderr, "Everything up-to-date\n");
    // ```
    //
    // (transport.c:1562-1564.) The summary line is gated on `!quiet` of its own,
    // so a quiet push that moved nothing says nothing at all.
    if nothing_moved && !verbose {
        return Ok((ExitCode::SUCCESS, !quiet, None));
    }

    // Nothing but matcher rejections: git never opened a transport report, so the
    // `To <url>` block is not printed at all.
    let wire_rows = outcome.statuses.iter().any(|s| !s.pre_transport);
    if wire_rows && status_block {
        eprintln!("To {}", outcome.url);
    }
    // Every rejected ref with its reason, which `advise_rejections` folds into
    // the single advice block git prints under the status list.
    let mut rejected: Vec<(&str, &str)> = Vec::new();
    // With the block suppressed there is nothing to list: `status_block` is false
    // only when no ref that reached the transport failed, so every row this loop
    // would have printed is an `Ok` one and skipping them changes no state.
    let listed = match status_block {
        true => outcome.statuses.as_slice(),
        false => &[][..],
    };
    // `int summary_width = transport_summary_width(refs);` (transport.c:900): every
    // summary below is padded to it.
    let width = push_proto::summary_width(repo, outcome);
    // `transport_print_push_status()` walks `remote_refs` three times — up to
    // date, then moved, then everything else (transport.c:864-897).
    let in_passes = (0..3).flat_map(|pass| listed.iter().filter(move |s| s.print_pass() == pass));
    for s in in_passes.filter(|s| !s.pre_transport) {
        let short = |oid: &ObjectId| push_proto::quickref_abbrev(repo, oid);
        // `print_ref_status` (transport.c:620): the left side is the LOCAL ref
        // (`ref->peer_ref`) and the right side is `report->ref_name` when the
        // server named one — a `proc-receive` hook turns `refs/for/main` into
        // whatever it really created — else the ref that was asked for. Both are
        // run through `prettify_refname`.
        let dst = s.report_name.as_deref().unwrap_or(&s.name);
        let src_dst = format!(
            "{} -> {}",
            short_ref(s.src.as_deref().unwrap_or(&s.name)),
            short_ref(dst)
        );
        match &s.result {
            // git lists an unchanged ref only under `-v`; the default block shows
            // just what moved.
            Ok(()) if s.up_to_date => {
                if verbose {
                    eprintln!(" = {:<width$} {src_dst}", "[up to date]");
                }
            }
            // `print_ok_ref_status()` tests `ref->deletion` first, which is what
            // keeps a delete of a ref the remote never had — old and new both
            // null — from being announced as a new branch.
            Ok(()) if s.new.is_null() => {
                eprintln!(" - {:<width$} {}", "[deleted]", short_ref(dst));
            }
            Ok(()) if s.old.is_null() => {
                // git names the created ref by its namespace: a branch, a tag, or
                // — for anything else, notes and remote-tracking refs included,
                // which `--mirror` pushes — the generic "new reference".
                let kind = if dst.starts_with("refs/tags/") {
                    "[new tag]"
                } else if dst.starts_with("refs/heads/") {
                    "[new branch]"
                } else {
                    "[new reference]"
                };
                // `%-*s` at `transport_summary_width()`, then one space
                // (transport.c:681-682).
                eprintln!(" * {kind:<width$} {src_dst}");
            }
            Ok(()) => {
                // `print_ok_ref_status`: a forced update is `+` with `...` between
                // the abbreviations and a trailing `(forced update)`; a plain one
                // is a blank flag with `..` and no trailer. `print_ref_status`
                // prints the summary as ` %c %-*s ` at `transport_summary_width()`,
                // which is why the shorter `..` form ends up one space wider than
                // the `...` one.
                let (flag, sep, msg) = if s.forced {
                    ('+', "...", " (forced update)")
                } else {
                    (' ', "..", "")
                };
                let summary = format!("{}{sep}{}", short(&s.old), short(&s.new));
                eprintln!(" {flag} {summary:<width$} {src_dst}{msg}");
            }
            Err(reason) => {
                any_failed = true;
                rejected.push((s.name.as_str(), reason.as_str()));
                // git colors the padded summary field alone (`color.transport` /
                // `color.transport.rejected`), leaving the space before the
                // refspec outside the span.
                // `print_one_push_status()`: a refusal that came back from the
                // server is `[remote rejected]`; one this side decided is
                // `[rejected]`. Both are padded to `TRANSPORT_SUMMARY_WIDTH`.
                // A command the server never answered is still
                // `REF_STATUS_EXPECTING_REPORT`: `print_ref_status('!',
                // "[remote failure]", …)` (transport.c:793-798).
                let label = if s.missing_report {
                    "[remote failure]"
                } else if s.remote_rejected {
                    "[remote rejected]"
                } else {
                    "[rejected]"
                };
                // `" %s%c %-*s%s "` (transport.c:635-636): the color span holds the
                // flag and the padded summary.
                let label = format!("! {label:<width$}");
                // ```c
                // case REF_STATUS_REMOTE_REJECT:
                //         print_ref_status('!', "[remote rejected]", ref,
                //                          ref->deletion ? NULL : ref->peer_ref,
                //                          ref->remote_status,
                //                          report, porcelain, summary_width);
                // ```
                //
                // (`print_one_push_report()`, transport.c:701-706.) A rejected
                // *deletion* is printed with `from = NULL`, so it names the
                // remote ref alone. `print_ref_status()` prints `<from> -> <to>`
                // only when `from` is non-NULL, and a deletion has no local side
                // worth naming — `git push --delete . main` refused by
                // `receive.denyCurrentBranch` reads `main`, never `main -> main`.
                // A deletion refused on this side keeps its `peer_ref`, the
                // `(delete)` placeholder ([`push_proto::RefStatus::rejected_from`]).
                let shown = match s.rejected_from() {
                    Some(from) => format!("{} -> {}", short_ref(from), short_ref(dst)),
                    None => short_ref(dst).to_string(),
                };
                let summary = super::color::PushColors::paint(&colors.rejected, &label);
                eprintln!(" {summary} {shown} ({reason})");
            }
        }
    }
    if any_failed {
        let failure = PushFailure { rejected, color: colors.error.clone() };
        return Ok((ExitCode::from(1), false, Some(failure)));
    }
    Ok((ExitCode::SUCCESS, nothing_moved && !quiet, None))
}

/// A push that failed, as `push_with_options()` reports it once `transport_push()`
/// is done: the refs that were rejected, with their reasons, for the advice, and
/// the `color.push.error` span for the summary line (empty for none).
struct PushFailure<'a> {
    rejected: Vec<(&'a str, &'a str)>,
    color: String,
}

impl PushFailure<'_> {
    /// The failure of a push no ref was rejected in. `push_with_options()` colors the line with
    /// `push_get_color(PUSH_COLOR_ERROR)` whatever the output format (builtin/push.c:395-398).
    fn without_rejections() -> Self {
        let color = super::color::PushColors::resolve(crate::setup::discover().ok().as_ref()).error;
        PushFailure { rejected: Vec::new(), color }
    }

    fn report(&self, url: &str) {
        // `color.push` / `color.push.error`. git closes the span *after* the
        // newline, so the reset lands at the start of the following line.
        let line = format!("error: failed to push some refs to '{url}'");
        if self.color.is_empty() {
            eprintln!("{line}");
        } else {
            eprint!("{}{line}\n\x1b[m", self.color);
        }
        advise_rejections(&self.rejected);
    }
}

/// The advice tail `do_push` (builtin/push.c) prints after the rejection block.
/// git folds every rejected ref into a reason bitmask and prints **one** hint,
/// picking the first reason in this fixed priority order; each hint is
/// suppressed by its own `advice.*` slot *and* by the umbrella
/// `advice.pushUpdateRejected` (which `advice.pushNonFastForward` also gates).
///
/// The reasons `set_ref_status_for_push()` produces map one-to-one onto the
/// bits, with the non-fast-forward rejection split by whether the rejected ref is
/// the checked-out branch, as `transport_push` splits `REJECT_NON_FF_HEAD` from
/// `REJECT_NON_FF_OTHER`.
fn advise_rejections(rejected: &[(&str, &str)]) {
    use crate::advice::Advice;

    if rejected.is_empty() {
        return;
    }
    let Ok(repo) = crate::setup::discover() else { return };
    if !Advice::PushUpdateRejected.enabled_in(&repo) {
        return;
    }
    // `resolve_refdup("HEAD")`: the full name of the branch HEAD points at, so a
    // rejected `refs/heads/main` on a checked-out `main` is the "current branch"
    // case and any other rejected branch is the "pushed branch tip" case.
    let head = repo
        .head_ref()
        .ok()
        .flatten()
        .map(|r| r.name().as_bstr().to_string());
    let non_ff_head = head.as_deref().is_some_and(|h| {
        rejected
            .iter()
            .any(|(n, reason)| *reason == "non-fast-forward" && *n == h)
    });
    let non_ff_other = rejected
        .iter()
        .any(|(n, reason)| *reason == "non-fast-forward" && Some(*n) != head.as_deref());
    let already_exists = rejected.iter().any(|(_, reason)| *reason == "already exists");
    let fetch_first = rejected.iter().any(|(_, reason)| *reason == "fetch first");
    let needs_force = rejected.iter().any(|(_, reason)| *reason == "needs force");
    let needs_update =
        rejected.iter().any(|(_, reason)| *reason == "remote ref updated since checkout");

    if non_ff_head {
        Advice::PushNonFFCurrent.advise_plain_in(
            &repo,
            "Updates were rejected because the tip of your current branch is behind\n\
             its remote counterpart. If you want to integrate the remote changes,\n\
             use 'git pull' before pushing again.\n\
             See the 'Note about fast-forwards' in 'git push --help' for details.",
        );
    } else if non_ff_other {
        Advice::PushNonFFMatching.advise_plain_in(
            &repo,
            "Updates were rejected because a pushed branch tip is behind its remote\n\
             counterpart. If you want to integrate the remote changes, use 'git pull'\n\
             before pushing again.\n\
             See the 'Note about fast-forwards' in 'git push --help' for details.",
        );
    } else if already_exists {
        Advice::PushAlreadyExists.advise_plain_in(
            &repo,
            "Updates were rejected because the tag already exists in the remote.",
        );
    } else if fetch_first {
        Advice::PushFetchFirst.advise_plain_in(
            &repo,
            "Updates were rejected because the remote contains work that you do not\n\
             have locally. This is usually caused by another repository pushing to\n\
             the same ref. If you want to integrate the remote changes, use\n\
             'git pull' before pushing again.\n\
             See the 'Note about fast-forwards' in 'git push --help' for details.",
        );
    } else if needs_force {
        // `message_advice_ref_needs_force` is the one that ends with a newline;
        // `vadvise()` stops at the terminator, so it prints no extra blank line.
        Advice::PushNeedsForce.advise_plain_in(
            &repo,
            "You cannot update a remote ref that points at a non-commit object,\n\
             or update a remote ref to make it point at a non-commit object,\n\
             without using the '--force' option.\n",
        );
    } else if needs_update {
        Advice::PushRefNeedsUpdate.advise_plain_in(
            &repo,
            "Updates were rejected because the tip of the remote-tracking branch has\n\
             been updated since the last checkout. If you want to integrate the\n\
             remote changes, use 'git pull' before pushing again.\n\
             See the 'Note about fast-forwards' in 'git push --help' for details.",
        );
    }
}

/// `--porcelain`: machine-readable output — `<flag>\t<ref>\t<summary>` per ref,
/// framed by `To <url>` and a trailing `Done`, on stdout.
fn report_porcelain<'a>(
    repo: &gix::Repository,
    outcome: &'a push_proto::Outcome,
    quiet: bool,
) -> Result<(ExitCode, bool, Option<PushFailure<'a>>)> {
    let mut any_failed = outcome.unpack.is_err();
    let mut rejected: Vec<(&str, &str)> = Vec::new();
    // `receive_unpack_status()`'s `error()` is send-pack's, on stderr whatever the format
    // (send-pack.c:744-746), and the -1 `receive_status()` returns with it is
    // `push_ret`, which keeps `Done` back (transport.c:1560-1561).
    if let Err(reason) = &outcome.unpack {
        eprintln!("error: remote unpack failed: {reason}");
    }
    let done = outcome.unpack.is_ok();
    // `if (!quiet || err)` (transport.c:1545) gates the status block whatever the
    // format is, so `push --porcelain -q` that went through prints its trailing
    // `Done` and nothing else. `err` is `push_had_errors()`: any ref that reached
    // the transport and came back neither OK nor up to date.
    let wire_err = outcome.unpack.is_err()
        || outcome
            .statuses
            .iter()
            .any(|s| !s.pre_transport && s.result.is_err());
    let status_block = !quiet || wire_err;
    let listed = match status_block {
        true => outcome.statuses.as_slice(),
        false => &[][..],
    };
    // `print_one_push_report()` writes the `To <url>` line ahead of the first ref it prints (transport.c:774-778), so
    // a push that has no ref to report, as when send-pack died under remote-curl, prints none.
    if status_block && !listed.is_empty() {
        println!("To {}", outcome.url);
    }
    // The same three walks over `remote_refs` as the human block
    // (transport.c:864-897); `--porcelain` passes `verbose`, so the first runs.
    for s in (0..3).flat_map(|pass| listed.iter().filter(move |s| s.print_pass() == pass)) {
        let short = |oid: &ObjectId| push_proto::quickref_abbrev(repo, oid);
        // `fprintf(stdout, "%c\t%s:%s\t", flag, from->name, to_name)` — the local
        // ref and the ref the server says it updated, both unshortened.
        let dst = s.report_name.as_deref().unwrap_or(&s.name);
        let refpair = format!("{}:{}", s.src.as_deref().unwrap_or(&s.name), dst);
        match &s.result {
            Ok(()) if s.up_to_date => println!("=\t{refpair}\t[up to date]"),
            Ok(()) if s.new.is_null() => println!("-\t:{dst}\t[deleted]"),
            Ok(()) if s.old.is_null() => {
                // `print_ok_ref_status()` names the namespace in porcelain form too:
                // anything outside `refs/tags/` and `refs/heads/` — the
                // remote-tracking refs `--mirror` pushes, notes — is a
                // `[new reference]` (transport.c:694-699).
                let kind = if dst.starts_with("refs/tags/") {
                    "[new tag]"
                } else if dst.starts_with("refs/heads/") {
                    "[new branch]"
                } else {
                    "[new reference]"
                };
                println!("*\t{refpair}\t{kind}");
            }
            Ok(()) => {
                let flag = if s.forced { "+" } else { " " };
                let sep = if s.forced { "..." } else { ".." };
                // `print_ref_status()` prints the summary and then, when the update carried
                // a reason, ` (<reason>)` — and a forced update carries `forced update`
                // whether or not anything went wrong (transport.c).
                let reason = if s.forced { " (forced update)" } else { "" };
                println!("{flag}\t{refpair}\t{}{sep}{}{reason}", short(&s.old), short(&s.new));
            }
            Err(reason) => {
                any_failed = true;
                rejected.push((s.name.as_str(), reason.as_str()));
                let label = match (s.missing_report, s.remote_rejected) {
                    (true, _) => "[remote failure]",
                    (false, true) => "[remote rejected]",
                    (false, false) => "[rejected]",
                };
                // `print_ref_status()` in porcelain form: `<from>:<to>`, or `:<to>`
                // when `from` is `NULL` (transport.c:632-636).
                let refpair = match s.rejected_from() {
                    Some(from) => format!("{from}:{dst}"),
                    None => format!(":{dst}"),
                };
                println!("!\t{refpair}\t{label} ({reason})");
            }
        }
    }
    if any_failed {
        // `push_with_options()` reports the failure whatever the output format is: the
        // machine-readable block is on stdout, and the failure line stays on stderr
        // next to the advice (builtin/push.c:392-409). `Done` still follows the
        // tracking refs (transport.c:1560-1561). The line takes `color.push`'s error color
        // there as well (builtin/push.c:395-398).
        let color = super::color::PushColors::resolve(Some(repo)).error;
        let failure = PushFailure { rejected, color };
        return Ok((ExitCode::from(1), done, Some(failure)));
    }
    Ok((ExitCode::SUCCESS, done, None))
}

/// Shorten a full ref name for display (`refs/heads/main` → `main`).
fn short_ref(name: &str) -> &str {
    // git's `prettify_refname`: the three well-known namespaces are stripped,
    // anything else (notes, replace, a custom hierarchy) prints in full.
    name.strip_prefix("refs/heads/")
        .or_else(|| name.strip_prefix("refs/tags/"))
        .or_else(|| name.strip_prefix("refs/remotes/"))
        .unwrap_or(name)
}

/// `die_if_repo_looks_like_ref()` (builtin/push.c:668-689, new in 2.56): a
/// repository argument with a non-empty tail after its first slash, that is
/// not a path (`file_exists()` is an `lstat()`, relative to the top of the
/// working tree `setup_git_directory()` moved to), and whose head names a
/// configured remote is refused with a hint splitting it into the two
/// arguments the user most likely meant.
///
/// Returns the head it looked up when the lookup ran without dying: git's
/// `remote_get(name.buf)` registers that name as a remote, which changes the
/// count `remotes_remote_for_branch()` later reads.
fn die_if_repo_looks_like_ref(repo: &gix::Repository, arg: &str) -> Option<String> {
    let (name, rest) = arg.split_once('/')?;
    let base = repo
        .workdir()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    if rest.is_empty() || std::fs::symlink_metadata(base.join(arg)).is_ok() {
        return None;
    }
    if !super::fetch::remote_is_configured(repo, name) {
        return Some(name.to_string());
    }
    eprintln!("fatal: '{arg}' is not a valid push target");
    crate::advice::Advice::PushRepoLooksLikeRef
        .advise_in(repo, &format!("Did you mean to use: git push {name} {rest}?"));
    std::process::exit(128);
}

/// The remote `git push` targets with no `<remote>` argument —
/// `remotes_pushremote_for_branch()` (remote.c:692-706): the current branch's
/// `pushRemote`, then `remote.pushDefault`, then [`remote_for_branch`].
///
/// `None` is `pushremote_get(NULL)` returning NULL (remote.c:792-818): a name none
/// of those keys spelled out — the sole remote, or `origin` — is not taken as a
/// URL alias, so without a `remote.<name>.url` it is no remote at all
/// (`valid_remote()`, remote.c:44-47).
/// `valid_remote()` (remote.c:44-47) on the remote `remotes_remote_get_1()`
/// (remote.c:805-833) builds from a given name: a name with no configured url
/// becomes its own url, which `add_url()` (remote.c:75-81) drops when empty.
/// So only the empty name without a `remote..url` is invalid.
fn push_remote_valid(repo: &gix::Repository, name: &str) -> bool {
    !name.is_empty() || !crate::config::multi_values(repo, "remote..url").is_empty()
}

fn default_push_remote(repo: &gix::Repository) -> Option<String> {
    let snap = repo.config_snapshot();
    let branch = repo
        .head()
        .ok()
        .and_then(|h| h.referent_name().map(|n| n.shorten().to_string()));

    if let Some(b) = &branch {
        if let Some(r) = snap.string(&format!("branch.{b}.pushRemote")) {
            return Some(r.to_string());
        }
    }
    if let Some(r) = snap.string("remote.pushDefault") {
        return Some(r.to_string());
    }
    if let Some(b) = &branch {
        if let Some(r) = snap.string(&format!("branch.{b}.remote")) {
            return Some(r.to_string());
        }
    }
    let name = remote_for_branch(repo, branch.as_deref(), &[]);
    let urls = crate::config::multi_values(repo, &format!("remote.{name}.url"));
    (!urls.is_empty()).then_some(name)
}

/// `remotes_remote_for_branch()` (remote.c:666-680): `branch.<name>.remote` when
/// it is set, otherwise the sole configured remote when there is exactly one,
/// otherwise `origin`.
///
/// `made` are the remotes earlier lookups already created under names no
/// configuration spells (`make_remote()`, remote.c:807) — `pushremote_get()`'s
/// own, and the head `die_if_repo_looks_like_ref()` asked about: each joins
/// `remote_state->remotes`, so each counts toward "exactly one".
fn remote_for_branch(repo: &gix::Repository, branch: Option<&str>, made: &[&str]) -> String {
    let configured = branch.and_then(|b| {
        repo.config_snapshot()
            .string(&format!("branch.{b}.remote"))
            .map(|v| v.to_string())
    });
    if let Some(name) = configured {
        return name;
    }
    let mut names = super::fetch::remotes_in_config_order(repo);
    for made in made {
        if !names.iter().any(|n| n == made) {
            names.push(made.to_string());
        }
    }
    match names.len() {
        1 => names.remove(0),
        _ => "origin".to_string(),
    }
}

/// The submodule steps of `transport_push()` (transport.c:1529-1580), between the
/// `pre-push` hook and `push_refs()`: `on-demand` and `only` push what the submodules
/// have not pushed, and then, as `check` does from the start, the push dies while
/// anything is still unpushed. A dry run has pushed nothing, so it does not look again.
fn recurse_into_submodules(
    repo: &gix::Repository,
    f: &Flags,
    remote_name: &str,
    requests: &[Request],
    lines: &[push_proto::PrePushRef],
    raw_refspecs: &[String],
) -> Result<()> {
    if f.recurse == Recurse::Off || repo.is_bare() {
        return Ok(());
    }
    // Every `ref->new_oid` that is not null.
    let mut commits: Vec<ObjectId> = requests.iter().map(|r| r.new).collect();
    commits.extend(lines.iter().map(|l| l.new));
    commits.retain(|id| !id.is_null());

    if f.recurse != Recurse::Check {
        let needs_pushing = unpushed_submodules(repo, &commits, remote_name)?;
        if !push_unpushed_submodules(repo, f, remote_name, raw_refspecs, &needs_pushing)? {
            return Err(die_now("failed to push all needed submodules"));
        }
        if f.dry_run {
            return Ok(());
        }
    }
    let needs_pushing = unpushed_submodules(repo, &commits, remote_name)?;
    if needs_pushing.is_empty() {
        return Ok(());
    }
    // `die_with_unpushed_submodules()` (transport.c:1361-1376).
    let mut text = "The following submodule paths contain changes that can\nnot be found on any remote:\n".to_string();
    for path in &needs_pushing {
        text.push_str(&format!("  {path}\n"));
    }
    text.push_str(
        "\nPlease try\n\n\tgit push --recurse-submodules=on-demand\n\nor cd to the path and use\n\n\tgit push\n\nto push them to a remote.\n\n",
    );
    crate::progress::write_stderr(text.as_bytes());
    Err(die_now("Aborting."))
}

/// `die()` with the message out before the connection closes: receive-pack shares this
/// stderr and reports the hang-up after it.
fn die_now(message: &str) -> anyhow::Error {
    crate::fatal::write_report("fatal: ", message);
    anyhow::Error::new(crate::fatal::Silent(128))
}

/// A git child in the submodule at `dir`, under `prepare_submodule_repo_env()`
/// (submodule.c:495-498) and with no stdin.
fn submodule_child(dir: &std::path::Path) -> Result<std::process::Command> {
    let mut cp = std::process::Command::new(crate::hosted::git_exe()?);
    cp.current_dir(dir).stdin(std::process::Stdio::null());
    // `sanitize_repo_env()` keeps the two variables that carry `-c` configuration.
    for name in crate::alternate_refs::LOCAL_REPO_ENV {
        if *name != "GIT_CONFIG_PARAMETERS" && *name != "GIT_CONFIG_COUNT" {
            cp.env_remove(name);
        }
    }
    cp.env("GIT_DIR", ".git");
    Ok(cp)
}

/// `validate_submodule_path()` (submodule.c:2455-2480): no component of a submodule's
/// path may be a symbolic link. Its callers exit 128 on the `error()`.
fn validate_submodule_path(top: &std::path::Path, path: &str) -> Result<()> {
    let is_link = |p: &str| std::fs::symlink_metadata(top.join(p)).is_ok_and(|m| m.file_type().is_symlink());
    let message = match path.match_indices('/').find(|(at, _)| is_link(&path[..*at])) {
        Some((at, _)) => format!(
            "expected '{}' in submodule path '{}' not to be a symbolic link",
            &path[..at],
            &path[..at]
        ),
        None if is_link(path) => format!("expected submodule path '{path}' not to be a symbolic link"),
        None => return Ok(()),
    };
    crate::fatal::write_report("error: ", &message);
    Err(anyhow::Error::new(crate::fatal::Silent(128)))
}

/// `for_each_remote_ref_submodule(path, has_remote, NULL) > 0`.
fn has_remote_ref(sub: &gix::Repository) -> bool {
    sub.references()
        .ok()
        .and_then(|refs| refs.remote_branches().ok().map(|mut it| it.next().is_some()))
        .unwrap_or(false)
}

/// `find_unpushed_submodules()` (submodule.c:1082-1121): the paths, sorted, of the
/// submodules that the commits no tracking ref of `remote_name` reaches moved to commits
/// none of the submodule's own remotes has.
fn unpushed_submodules(
    repo: &gix::Repository,
    commits: &[ObjectId],
    remote_name: &str,
) -> Result<std::collections::BTreeSet<String>> {
    let mut needs_pushing = std::collections::BTreeSet::new();
    let Some(top) = repo.workdir() else { return Ok(needs_pushing) };
    let after: Vec<ObjectId> = commits
        .iter()
        .filter_map(|id| Some(repo.find_object(*id).ok()?.peel_to_commit().ok()?.id))
        .collect();
    let prefix = format!("refs/remotes/{remote_name}/");
    let before: Vec<ObjectId> = repo
        .references()?
        .all()?
        .filter_map(|r| r.ok())
        .filter(|r| r.name().as_bstr().starts_with(prefix.as_bytes()))
        .filter_map(|mut r| r.peel_to_id().ok().map(|id| id.detach()))
        .collect();

    let mut path_of_name: std::collections::HashMap<String, String> = Default::default();
    for sm in repo.submodules()?.into_iter().flatten() {
        path_of_name.insert(sm.name().to_string(), sm.path()?.to_string());
    }
    for (name, entries) in super::fetch::collect_changed_submodules(repo, &after, &before)? {
        // `submodule_from_name()`, else `default_name_or_path()`, which is the name only
        // while a repository is checked out there; the open below asks that.
        let path = path_of_name.get(&name).cloned().unwrap_or(name);
        let ids: std::collections::BTreeSet<ObjectId> = entries.into_iter().map(|(_, id)| id).collect();
        if submodule_needs_pushing(top, &path, &ids)? {
            needs_pushing.insert(path);
        }
    }
    Ok(needs_pushing)
}

/// `submodule_needs_pushing()` (submodule.c:1036-1080). A submodule that is not there, or
/// lacks one of `commits`, or has one no ref reaches, is not pushed
/// (`submodule_has_commits()`, :992-1034), and neither is one without tracking refs.
fn submodule_needs_pushing(
    top: &std::path::Path,
    path: &str,
    commits: &std::collections::BTreeSet<ObjectId>,
) -> Result<bool> {
    validate_submodule_path(top, path)?;
    let dir = top.join(path);
    let Ok(sub) = gix::open(&dir) else { return Ok(false) };
    for id in commits {
        match sub.find_header(*id) {
            Ok(header) if header.kind() == gix::object::Kind::Commit => {}
            Ok(header) => {
                return Err(die_now(&format!(
                    "submodule entry '{path}' ({id}) is a {}, not a commit",
                    header.kind()
                )))
            }
            Err(_) => return Ok(false),
        }
    }
    let rev_list = |not: &str| -> Result<std::process::Output> {
        let mut cp = submodule_child(&dir)?;
        cp.args(["rev-list", "-n", "1"])
            .args(commits.iter().map(|id| id.to_string()))
            .args(["--not", not])
            .stderr(std::process::Stdio::inherit());
        Ok(cp.output()?)
    };
    let unreferenced = rev_list("--all")?;
    if !unreferenced.status.success() || !unreferenced.stdout.is_empty() || !has_remote_ref(&sub) {
        return Ok(false);
    }
    Ok(!rev_list("--remotes")?.stdout.is_empty())
}

/// `push_unpushed_submodules()` (submodule.c:1207-1256): `push-check` in every submodule,
/// then a push in each. The remote and the refspecs are handed on only when the remote is
/// a configured one. `false` when a push failed.
fn push_unpushed_submodules(
    repo: &gix::Repository,
    f: &Flags,
    remote_name: &str,
    raw_refspecs: &[String],
    needs_pushing: &std::collections::BTreeSet<String>,
) -> Result<bool> {
    let Some(top) = repo.workdir().filter(|_| !needs_pushing.is_empty()) else { return Ok(true) };
    let configured = super::fetch::remote_is_configured(repo, remote_name);
    if configured {
        let head = repo
            .head()?
            .referent_name()
            .map_or_else(|| "HEAD".to_string(), |name| name.as_bstr().to_string());
        for path in needs_pushing {
            validate_submodule_path(top, path)?;
            let status = submodule_child(&top.join(path))?
                .args(["submodule--helper", "push-check", &head, remote_name])
                .args(raw_refspecs)
                .stdout(std::process::Stdio::null())
                .status()?;
            if !status.success() {
                return Err(die_now(&format!("process for submodule '{path}' failed")));
            }
        }
    }
    let mut all_pushed = true;
    for path in needs_pushing {
        crate::progress::write_stderr(format!("Pushing submodule '{path}'\n").as_bytes());
        // `push_submodule()` (submodule.c:1123-1168).
        validate_submodule_path(top, path)?;
        let dir = top.join(path);
        if !gix::open(&dir).is_ok_and(|sub| has_remote_ref(&sub)) {
            continue;
        }
        let mut cp = submodule_child(&dir)?;
        cp.args(["push", "--recurse-submodules=only-is-on-demand"]);
        if f.dry_run {
            cp.arg("--dry-run");
        }
        cp.args(f.push_options.iter().map(|option| format!("--push-option={option}")));
        if configured {
            cp.arg(remote_name).args(raw_refspecs);
        }
        if !cp.status()?.success() {
            crate::progress::write_stderr(format!("Unable to push submodule '{path}'\n").as_bytes());
            all_pushed = false;
        }
    }
    Ok(all_pushed)
}

/// Whether `commit` is reachable from `tip` (git's `repo_in_merge_bases`): true
/// when `commit` is a merge-base of `tip` with itself, i.e. an ancestor of `tip`.
fn reachable(repo: &gix::Repository, commit: ObjectId, tip: ObjectId) -> bool {
    if commit == tip {
        return true;
    }
    match repo.merge_bases_many(tip, &[commit]) {
        Ok(bases) => bases.iter().any(|b| b.detach() == commit),
        Err(_) => false,
    }
}

/// Expand a pattern refspec — `[+]<src-prefix>*<src-suffix>:<dst-prefix>*<dst-suffix>`
/// — into one [`Request`] per matching local ref.
///
/// Ports the glob half of git's `match_push_refs`: exactly one `*` on each side,
/// the text it matched on the source carried into the destination, and a missing
/// destination meaning "same name over there". The refs are walked once, in name
/// order, so the pushed set is deterministic.
///
/// Only refs are matched, never revisions: `refs/heads/*` cannot select a commit,
/// which is why this is separate from [`parse_refspec`]'s `rev_parse_single`.
pub(super) fn expand_pattern_refspec(
    repo: &gix::Repository,
    spec: &str,
    force: bool,
) -> Result<Vec<Request>> {
    let original = spec;
    let (spec, force) = match spec.strip_prefix('+') {
        Some(rest) => (rest, true),
        None => (spec, force),
    };
    let (src, dst) = match spec.rsplit_once(':') {
        Some((s, d)) => (s, d),
        None => (spec, spec),
    };
    // `refspec_item_init_or_die()` names the refspec **as it was written** and says
    // nothing else — the `+` included, and no explanation of which rule was broken:
    //
    // ```c
    // void refspec_item_init_or_die(struct refspec_item *item, const char *refspec,
    //                               int fetch)
    // {
    //         if (!refspec_item_init(item, refspec, fetch))
    //                 die(_("invalid refspec '%s'"), refspec);
    // }
    // ```
    //
    // (refspec.c:198-203.)
    if src.matches('*').count() != 1 || dst.matches('*').count() != 1 {
        crate::git_fatal!("invalid refspec '{original}'");
    }
    let (src_prefix, src_suffix) = src.split_once('*').expect("checked above");
    let (dst_prefix, dst_suffix) = dst.split_once('*').expect("checked above");
    let src_prefix = full_ref_name(src_prefix);
    let dst_prefix = full_ref_name(dst_prefix);

    let mut out = Vec::new();
    let mut names: Vec<(String, ObjectId)> = Vec::new();
    for r in repo.references()?.all()? {
        let r = r.map_err(|e| anyhow!("{e}"))?;
        let name = r.name().as_bstr().to_str().map_err(|e| anyhow!("{e}"))?.to_string();
        if let Some(id) = r.try_id() {
            names.push((name, id.detach()));
        }
    }
    names.sort_by(|a, b| a.0.cmp(&b.0));

    for (name, id) in names {
        let Some(rest) = name.strip_prefix(src_prefix.as_str()) else { continue };
        let Some(matched) = rest.strip_suffix(src_suffix) else { continue };
        // A zero-width capture is a match like any other. `match_name_with_pattern()`
        // measures the two ends and copies whatever lies between them, with no
        // lower bound on its length, so `refs/heads/main*` matches
        // `refs/heads/main` and splices nothing into the destination. The name
        // that comes out — `refs/heads/zero/` for `refs/heads/zero/*` — is one
        // git will not write, but the refusal belongs to the ref-update layer:
        // dropping the match here reports `Everything up-to-date` where git
        // reports `! [remote rejected] main -> zero/ (funny refname)`.
        out.push(Request {
            name: format!("{dst_prefix}{matched}{dst_suffix}"),
            src: Some(name.clone()),
            new: id,
            force,
            expected: None,
            only_if_absent: false, check_reachable: None, explicit_delete: false, unqualified_dst: None, explicit: false,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build the fixture repo with **no external git and no subprocess** — every
    /// object is written through `gix`, the same library the engine itself runs
    /// on. A test suite for a VCS must not ask another VCS to set up its state:
    /// on a machine where `git` on `PATH` *is* this binary that is circular, and
    /// on one where it is not, the fixture is whatever foreign implementation
    /// happened to be installed.
    ///
    /// Layout:
    ///
    ///   main:  c1 ──(v1, annotated)── c2 ──(light, lightweight)
    ///   side:  c1 ── s1 ──(vside, annotated)
    ///
    /// so one tag of each kind sits on `main`'s history and one annotated tag
    /// sits off it.
    fn fixture(tag: &str) -> std::path::PathBuf {
        use gix::refs::transaction::{Change, LogChange, PreviousValue, RefEdit, RefLog};

        let dir = std::env::temp_dir().join(format!("zvcs-followtags-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir fixture");
        let repo = gix::init(&dir).expect("init fixture");

        let sig = gix::actor::Signature {
            name: "t".into(),
            email: "t@e".into(),
            time: gix::date::Time::new(0, 0),
        };
        let empty_tree = repo.write_object(gix::objs::Tree::empty()).expect("tree").detach();

        // One commit on top of `parents`, returning its id.
        let commit = |message: &str, parents: Vec<ObjectId>| -> ObjectId {
            repo.write_object(gix::objs::Commit {
                tree: empty_tree,
                parents: parents.into(),
                author: sig.clone(),
                committer: sig.clone(),
                encoding: None,
                message: message.into(),
                extra_headers: Vec::new(),
            })
            .expect("commit")
            .detach()
        };
        // An annotated tag object pointing at `target`, returning the TAG's id —
        // the thing that makes the ref annotated rather than lightweight.
        let annotate = |name: &str, target: ObjectId| -> ObjectId {
            repo.write_object(gix::objs::Tag {
                target,
                target_kind: gix::object::Kind::Commit,
                name: name.into(),
                tagger: Some(sig.clone()),
                message: format!("annotated {name}").into(),
                pgp_signature: None,
            })
            .expect("tag object")
            .detach()
        };
        let point = |full_name: &str, id: ObjectId| {
            repo.edit_reference(RefEdit {
                change: Change::Update {
                    log: LogChange { mode: RefLog::AndReference, force_create_reflog: false, message: "fixture".into() },
                    expected: PreviousValue::Any,
                    new: Target::Object(id),
                },
                name: full_name.try_into().expect("ref name"),
                deref: false,
            })
            .expect("edit ref");
        };

        let c1 = commit("c1", vec![]);
        let c2 = commit("c2", vec![c1]);
        let s1 = commit("s1", vec![c1]);

        point("refs/heads/main", c2);
        point("refs/heads/side", s1);
        point("refs/tags/v1", annotate("v1", c1)); // annotated, on main
        point("refs/tags/light", c2); // lightweight, on main
        point("refs/tags/vside", annotate("vside", s1)); // annotated, off main

        // HEAD → main, so `head_id()` is the tip the tests push.
        repo.edit_reference(RefEdit {
            change: Change::Update {
                log: LogChange { mode: RefLog::AndReference, force_create_reflog: false, message: "fixture".into() },
                expected: PreviousValue::Any,
                new: Target::Symbolic("refs/heads/main".try_into().expect("ref name")),
            },
            name: "HEAD".try_into().expect("ref name"),
            deref: false,
        })
        .expect("point HEAD");

        dir
    }

    /// The name of every ref `append_followed_tags` added to a push of `main`.
    fn followed(dir: &std::path::Path) -> Vec<String> {
        let repo = gix::open(dir).expect("open fixture");
        let tip = repo.head_id().expect("head").detach();
        let mut requests = vec![Request {
            src: Some("refs/heads/main".into()),
            name: "refs/heads/main".into(),
            new: tip,
            force: false,
            expected: None,
            only_if_absent: false, check_reachable: None, explicit_delete: false, unqualified_dst: None, explicit: false,
        }];
        append_followed_tags(&repo, &mut requests).expect("append");
        requests.into_iter().skip(1).map(|r| r.name).collect()
    }

    #[test]
    fn follows_only_annotated_tags_reachable_from_the_pushed_tip() {
        let dir = fixture("select");
        assert_eq!(
            followed(&dir),
            vec!["refs/tags/v1".to_string()],
            "v1 is annotated and on main's history; `light` is lightweight and \
             `vside` is annotated but only on side"
        );
    }

    #[test]
    fn followed_tags_are_marked_absent_only_and_never_forced() {
        let dir = fixture("flags");
        let repo = gix::open(&dir).expect("open fixture");
        let tip = repo.head_id().expect("head").detach();
        let mut requests = vec![Request {
            src: Some("refs/heads/main".into()),
            name: "refs/heads/main".into(),
            new: tip,
            // Even under `--force`, a followed tag must not inherit the force bit.
            force: true,
            expected: None,
            only_if_absent: false, check_reachable: None, explicit_delete: false, unqualified_dst: None, explicit: false,
        }];
        append_followed_tags(&repo, &mut requests).expect("append");

        let tag = requests.last().expect("a tag was added");
        assert_eq!(tag.name, "refs/tags/v1");
        // The pushed id must be the TAG OBJECT, not the commit it peels to.
        // Pushing the peeled id publishes a lightweight tag under an annotated
        // tag's name and makes every later fetch report "would clobber
        // existing tag" — which is exactly what happened to six real tags.
        let pushed = repo.find_object(tag.new).expect("pushed object exists");
        assert_eq!(pushed.kind, gix::object::Kind::Tag, "pushed the tag object");
        assert!(!tag.force, "a followed tag is an addition, never a clobber");
        assert!(tag.only_if_absent, "the wire layer drops it when the remote has it");
    }

    #[test]
    fn a_deletion_only_push_follows_nothing() {
        let dir = fixture("delete");
        let repo = gix::open(&dir).expect("open fixture");
        let mut requests = vec![Request {
            src: Some("refs/heads/gone".into()),
            name: "refs/heads/gone".into(),
            new: gix::hash::ObjectId::null(repo.object_hash()),
            force: false,
            expected: None,
            only_if_absent: false, check_reachable: None, explicit_delete: false, unqualified_dst: None, explicit: false,
        }];
        append_followed_tags(&repo, &mut requests).expect("append");
        assert_eq!(requests.len(), 1, "no tips to be reachable from, so no tags");
    }
}

/// One step of `OPT__VERBOSITY()`'s shared counter, ported from
/// `parse_opt_verbosity_cb()` (parse-options-cb.c:75-85). `more` is `-v`
/// (`opt->short_name == 'v'`), its absence `-q`. Crossing zero *resets* to ±1
/// instead of stepping, which is what makes `-v -q` quiet rather than neutral.
fn bump_verbosity(current: i32, more: bool) -> i32 {
    match more {
        true if current >= 0 => current + 1,
        true => 1,
        false if current <= 0 => current - 1,
        false => -1,
    }
}
