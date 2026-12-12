//! Port `cli/cmd-model.js` — `emora model`: profile list/save/use/rm,
//! shortcut `set <provider> [model]`, dan selector interaktif
//! (profile tersimpan → provider → API key → live scan model → alias).
//!
//! Divergensi: config ditulis ke config.yml (JS setEnv → config.yml juga
//! lewat core/config.js; sebagian jalur lama .env). Live scan memakai
//! get_provider_models / fetch_custom_models Fase 3/5.

use std::process::ExitCode;

use emora_core::model_profiles::{format_list, ModelProfiles, ProfileEnv};
use emora_provider::{fetch_custom_models, get_provider_models, provider_meta, PROVIDERS};

use crate::runtime::{apply_config_pairs, AppContext};
use crate::select::{
    error_line, input, section_footer, section_header, select, success_line, warn_line, Choice,
};

fn profile_env(ctx: &AppContext) -> ProfileEnv {
    let env = ctx.env_snapshot(&[]);
    ProfileEnv {
        provider: env.get("MODEL_PROVIDER").unwrap_or("").to_string(),
        api_key: env.get("MODEL_API").unwrap_or("").to_string(),
        url: env.get("MODEL_URL").unwrap_or("").to_string(),
        model: env.get("MODEL_NAME").unwrap_or("").to_string(),
        compat: env.get("MODEL_COMPAT").unwrap_or("").to_string(),
    }
}

pub async fn cmd_model(ctx: &AppContext, args: &[String]) -> ExitCode {
    let store = ModelProfiles::new(&ctx.root);
    match args.first().map(String::as_str) {
        Some("list") => {
            let env = ctx.env_snapshot(&[]);
            println!(
                "{}",
                format_list(
                    &store.list_profiles(),
                    env.get("MODEL_PROVIDER").unwrap_or(""),
                    env.get("MODEL_NAME").unwrap_or(""),
                )
            );
            return ExitCode::SUCCESS;
        }
        Some("save") => {
            let name = args.get(1).map(String::as_str).unwrap_or("");
            return match store.save_profile(name, &profile_env(ctx)) {
                Ok(_) => {
                    success_line(&format!(
                        "Profile \"{name}\" tersimpan (dari konfigurasi aktif)."
                    ));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    error_line(&e);
                    ExitCode::FAILURE
                }
            };
        }
        Some("use") => {
            let name = args.get(1).map(String::as_str).unwrap_or("");
            return match store.use_profile(name) {
                Ok((p, pairs)) => match apply_config_pairs(&ctx.root, &pairs) {
                    Ok(()) => {
                        success_line(&format!(
                            "Beralih ke \"{name}\": {}/{}",
                            p.provider, p.model
                        ));
                        println!("     Restart TUI/gateway agar session baru memakai config ini.");
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        error_line(&e);
                        ExitCode::FAILURE
                    }
                },
                Err(e) => {
                    error_line(&e);
                    ExitCode::FAILURE
                }
            };
        }
        Some("rm") | Some("remove") => {
            let name = args.get(1).map(String::as_str).unwrap_or("");
            return match store.remove_profile(name) {
                Ok(()) => {
                    success_line(&format!("Profile \"{name}\" dihapus."));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    error_line(&e);
                    ExitCode::FAILURE
                }
            };
        }
        Some("set") => return cmd_model_set(ctx, args),
        _ => {}
    }
    cmd_model_interactive(ctx, &store).await
}

fn cmd_model_set(ctx: &AppContext, args: &[String]) -> ExitCode {
    let Some(provider) = args.get(1) else {
        error_line("Gunakan: emora model set <provider> [model]");
        eprintln!(
            "     Provider: {}",
            PROVIDERS
                .iter()
                .map(|p| p.key)
                .collect::<Vec<_>>()
                .join(", ")
        );
        return ExitCode::FAILURE;
    };
    let Some(meta) = provider_meta(provider) else {
        error_line(&format!("Provider tidak dikenal: {provider}"));
        return ExitCode::FAILURE;
    };
    let model = args[2..].join(" ");
    if model.chars().count() > 200 {
        error_line("Nama model >200 chars, ditolak.");
        return ExitCode::FAILURE;
    }
    let mut pairs = vec![("MODEL_PROVIDER".to_string(), provider.clone())];
    if let Some(base) = meta.base_url {
        if provider != "ollama" && provider != "custom" {
            pairs.push(("MODEL_URL".to_string(), base.to_string()));
        }
    }
    if !model.is_empty() {
        pairs.push(("MODEL_NAME".to_string(), model));
    } else if !meta.default_model.is_empty() {
        pairs.push(("MODEL_NAME".to_string(), meta.default_model.to_string()));
    }
    match apply_config_pairs(&ctx.root, &pairs) {
        Ok(()) => {
            let env = ctx.env_snapshot(&[]);
            success_line(&format!(
                "Provider: {provider}  →  Model: {}",
                env.get("MODEL_NAME").unwrap_or("(belum diset)")
            ));
            ExitCode::SUCCESS
        }
        Err(e) => {
            error_line(&e);
            ExitCode::FAILURE
        }
    }
}

async fn cmd_model_interactive(ctx: &AppContext, store: &ModelProfiles) -> ExitCode {
    let env = ctx.env_snapshot(&[]);
    let cur_provider = env.get("MODEL_PROVIDER").unwrap_or("ollama").to_string();
    let cur_model = env.get("MODEL_NAME").unwrap_or("—").to_string();
    section_header(
        "MODEL SELECTOR",
        &format!("Aktif: {cur_provider}  /  {cur_model}"),
    );

    let saved = store.list_profiles();
    let mut choices: Vec<Choice> = Vec::new();
    for (name, p) in &saved {
        let active = if p.provider == cur_provider && p.model == cur_model {
            " [AKTIF]"
        } else {
            ""
        };
        choices.push(Choice::new(
            format!("★ {:<28} ({}/{}){active}", name, p.provider, p.model),
            format!("profile:{name}"),
        ));
    }
    for meta in PROVIDERS {
        choices.push(Choice::new(
            format!("{:<28} [{}]", meta.label, meta.tier.to_uppercase()),
            format!("provider:{}", meta.key),
        ));
    }
    choices.push(Choice::new(
        "🗑️  Hapus Model Custom / Profile Tersimpan",
        "__delete__",
    ));

    let selected = match select(
        "Pilih model tersimpan, provider baru, atau kelola profile:",
        &choices,
    ) {
        Ok(v) => v,
        Err(_) => {
            section_footer();
            return ExitCode::FAILURE;
        }
    };
    if selected == "__back__" {
        section_footer();
        return ExitCode::SUCCESS;
    }
    if selected == "__delete__" {
        return delete_flow(store);
    }
    if let Some(name) = selected.strip_prefix("profile:") {
        return match store.use_profile(name) {
            Ok((p, pairs)) => match apply_config_pairs(&ctx.root, &pairs) {
                Ok(()) => {
                    success_line(&format!(
                        "Berhasil beralih ke profile tersimpan \"{name}\": {} / {}",
                        p.provider, p.model
                    ));
                    section_footer();
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    error_line(&e);
                    section_footer();
                    ExitCode::FAILURE
                }
            },
            Err(e) => {
                error_line(&e);
                section_footer();
                ExitCode::FAILURE
            }
        };
    }

    let provider = selected
        .strip_prefix("provider:")
        .unwrap_or(&selected)
        .to_string();
    let Some(meta) = provider_meta(&provider) else {
        error_line(&format!("Provider tidak dikenal: {provider}"));
        section_footer();
        return ExitCode::FAILURE;
    };
    let mut pairs = vec![("MODEL_PROVIDER".to_string(), provider.clone())];
    if let Some(base) = meta.base_url {
        if provider != "ollama" && provider != "custom" {
            pairs.push(("MODEL_URL".to_string(), base.to_string()));
        }
    }
    if provider == "ollama" {
        // JS deleteConfig MODEL_URL; di sini kosongkan.
        pairs.push(("MODEL_URL".to_string(), String::new()));
    }
    let _ = apply_config_pairs(&ctx.root, &pairs);

    // API key (semua kecuali ollama).
    let mut cur_key = env
        .get("MODEL_API")
        .or_else(|| env.get(&format!("{}_API_KEY", provider.to_uppercase())))
        .unwrap_or("")
        .to_string();
    if provider != "ollama" {
        if let Some(key_url) = meta.key_url {
            println!("  ℹ Dapatkan API Key {} di: {key_url}", meta.label);
        }
        let label = if cur_key.is_empty() {
            format!("{} API Key:", meta.label)
        } else {
            format!(
                "{} API Key (Enter untuk tetap pakai yang tersimpan):",
                meta.label
            )
        };
        match input(&label, "", true) {
            Ok(v) if !v.trim().is_empty() => {
                cur_key = v.trim().to_string();
                let mut key_pairs = vec![("MODEL_API".to_string(), cur_key.clone())];
                let env_key = match provider.as_str() {
                    "anthropic" => Some("ANTHROPIC_API_KEY"),
                    "huggingface" => Some("HUGGINGFACE_API_KEY"),
                    "openai" => Some("OPENAI_API_KEY"),
                    "groq" => Some("GROQ_API_KEY"),
                    "gemini" => Some("GEMINI_API_KEY"),
                    "openrouter" => Some("OPENROUTER_API_KEY"),
                    _ => None,
                };
                if let Some(k) = env_key {
                    key_pairs.push((k.to_string(), cur_key.clone()));
                }
                let _ = apply_config_pairs(&ctx.root, &key_pairs);
            }
            Ok(_) => {}
            Err(_) => {
                section_footer();
                return ExitCode::FAILURE;
            }
        }
    }

    if provider == "custom" {
        return custom_flow(ctx, store, &cur_key).await;
    }

    // Scan model provider (live + fallback hardcoded dari Fase 3).
    println!("  Scanning live models dari {}...", meta.label);
    let env2 = ctx.env_snapshot(&[]);
    let models =
        get_provider_models(&env2, &provider, Some(&cur_key), &ctx.root.join(".emora")).await;
    let chosen_model = if !models.is_empty() {
        success_line(&format!("Ditemukan {} model (live scan)", models.len()));
        let mut model_choices: Vec<Choice> = models
            .iter()
            .map(|m| Choice::new(m.label.clone(), m.id.clone()))
            .collect();
        model_choices.push(Choice::new("Ketik nama model sendiri...", "__custom__"));
        match select("Pilih model:", &model_choices) {
            Ok(v) if v == "__custom__" => match input("Nama model:", "", false) {
                Ok(m) => m,
                Err(_) => {
                    section_footer();
                    return ExitCode::FAILURE;
                }
            },
            Ok(v) if v == "__back__" => {
                section_footer();
                return ExitCode::SUCCESS;
            }
            Ok(v) => v,
            Err(_) => {
                section_footer();
                return ExitCode::FAILURE;
            }
        }
    } else {
        warn_line("Gagal scan live model.");
        match input("Nama model:", meta.default_model, false) {
            Ok(m) => m,
            Err(_) => {
                section_footer();
                return ExitCode::FAILURE;
            }
        }
    };
    let _ = apply_config_pairs(
        &ctx.root,
        &[("MODEL_NAME".to_string(), chosen_model.clone())],
    );

    let default_alias = format!("{provider}({chosen_model})");
    let alias = input(
        &format!("Nama alias untuk profile ini (default: {default_alias}):"),
        &default_alias,
        false,
    )
    .unwrap_or_else(|_| default_alias.clone());
    let alias = if alias.trim().is_empty() {
        default_alias
    } else {
        alias.trim().to_string()
    };
    let _ = store.save_profile(&alias, &profile_env(ctx));
    success_line(&format!(
        "Provider: {provider}  →  Model: {chosen_model} (Alias: {alias})"
    ));
    section_footer();
    ExitCode::SUCCESS
}

fn delete_flow(store: &ModelProfiles) -> ExitCode {
    let profiles = store.list_profiles();
    let endpoints = store.list_custom_endpoints();
    let mut choices: Vec<Choice> = profiles
        .keys()
        .map(|n| Choice::new(format!("Profile: {n}"), format!("profile:{n}")))
        .collect();
    for name in endpoints.keys() {
        if !profiles.contains_key(name) {
            choices.push(Choice::new(
                format!("Custom Endpoint: {name}"),
                format!("ep:{name}"),
            ));
        }
    }
    if choices.is_empty() {
        warn_line("Belum ada model tersimpan atau custom profile yang bisa dihapus.");
        section_footer();
        return ExitCode::SUCCESS;
    }
    match select("Pilih model custom/profile yang akan dihapus:", &choices) {
        Ok(v) => {
            let (kind, name) = v.split_once(':').unwrap_or(("", &v));
            if kind == "profile" {
                let _ = store.remove_profile(name);
                let _ = store.remove_custom_endpoint(name);
            } else {
                let _ = store.remove_custom_endpoint(name);
            }
            success_line(&format!(
                "Model custom/profile \"{name}\" berhasil dihapus."
            ));
            section_footer();
            ExitCode::SUCCESS
        }
        Err(_) => {
            section_footer();
            ExitCode::FAILURE
        }
    }
}

async fn custom_flow(ctx: &AppContext, store: &ModelProfiles, cur_key: &str) -> ExitCode {
    let endpoints = store.list_custom_endpoints();
    let mut choices: Vec<Choice> = endpoints
        .iter()
        .map(|(name, ep)| Choice::new(format!("{name} ({})", ep.url), name.clone()))
        .collect();
    choices.push(Choice::new(
        "➕ Tambah Custom Endpoint URL Baru...",
        "__new__",
    ));
    let chosen = match select("Pilih Custom Endpoint:", &choices) {
        Ok(v) => v,
        Err(_) => {
            section_footer();
            return ExitCode::FAILURE;
        }
    };
    let (target_url, ep_name) = if chosen == "__new__" {
        let url = match input(
            "Masukkan URL Custom Endpoint (mis. http://localhost:11434/v1):",
            "",
            false,
        ) {
            Ok(v) => v,
            Err(_) => {
                section_footer();
                return ExitCode::FAILURE;
            }
        };
        let name = match input(
            "Nama Alias untuk model ini (mis. duzzu(gemini 3.6 flash)):",
            "",
            false,
        ) {
            Ok(v) => v,
            Err(_) => {
                section_footer();
                return ExitCode::FAILURE;
            }
        };
        (url, name)
    } else {
        let url = endpoints
            .get(&chosen)
            .map(|e| e.url.clone())
            .unwrap_or_default();
        (url, chosen)
    };
    let _ = apply_config_pairs(&ctx.root, &[("MODEL_URL".to_string(), target_url.clone())]);

    println!("  Live scanning models dari {target_url}...");
    let allow_lan = ctx.env_snapshot(&[]).get("ALLOW_LAN_PROBE") == Some("true");
    let live = fetch_custom_models(&target_url, cur_key, allow_lan).await;
    let selected_model = if !live.is_empty() {
        success_line(&format!(
            "Ditemukan {} model live dari {target_url}",
            live.len()
        ));
        let mut model_choices: Vec<Choice> = live
            .iter()
            .map(|m| Choice::new(m.name.clone(), m.id.clone()))
            .collect();
        model_choices.push(Choice::new("Ketik nama model manual...", "__manual__"));
        match select("Pilih model live:", &model_choices) {
            Ok(v) if v == "__manual__" => input("Nama model:", "", false).unwrap_or_default(),
            Ok(v) => v,
            Err(_) => {
                section_footer();
                return ExitCode::FAILURE;
            }
        }
    } else {
        warn_line("Gagal scan live model dari URL tersebut.");
        input("Nama model manual:", "", false).unwrap_or_default()
    };
    let _ = apply_config_pairs(
        &ctx.root,
        &[("MODEL_NAME".to_string(), selected_model.clone())],
    );
    let final_alias = if ep_name.contains('(') {
        ep_name
    } else {
        format!("{ep_name}({selected_model})")
    };
    let _ = store.save_profile(&final_alias, &profile_env(ctx));
    success_line(&format!(
        "Model custom tersimpan dengan alias \"{final_alias}\""
    ));
    section_footer();
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn model_set_save_use_rm_list() {
        let dir = std::env::temp_dir().join(format!("emora-model-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ctx = AppContext::new(dir.clone());
        assert_eq!(
            cmd_model(&ctx, &["set".into(), "groq".into()]).await,
            ExitCode::SUCCESS
        );
        assert_eq!(
            ctx.config().get_raw("MODEL_PROVIDER").as_deref(),
            Some("groq")
        );
        assert!(ctx.config().get_raw("MODEL_NAME").is_some());
        assert_eq!(
            cmd_model(&ctx, &["set".into(), "ngawur".into()]).await,
            ExitCode::FAILURE
        );
        assert_eq!(
            cmd_model(&ctx, &["save".into(), "uji".into()]).await,
            ExitCode::SUCCESS
        );
        assert_eq!(cmd_model(&ctx, &["list".into()]).await, ExitCode::SUCCESS);
        assert_eq!(
            cmd_model(&ctx, &["use".into(), "uji".into()]).await,
            ExitCode::SUCCESS
        );
        assert_eq!(
            cmd_model(&ctx, &["rm".into(), "uji".into()]).await,
            ExitCode::SUCCESS
        );
        std::fs::remove_dir_all(dir).ok();
    }
}
