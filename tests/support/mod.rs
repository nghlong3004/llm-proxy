use llm_proxy::config::Providers;

/// Configure a model map without opening a provider client or reading credentials.
pub fn mapped(provider: &str, models: &[(&str, &str)]) -> Providers {
    let mut providers = Providers::default();
    let mappings = if provider == "codex" {
        &mut providers.codex.models
    } else {
        let settings = toml::from_str(
            "type = 'openai_compatible'\nbase_url = 'http://127.0.0.1:1'\napi_key_env = 'MOCK_KEY'",
        )
        .unwrap();
        &mut providers
            .compatible
            .entry(provider.into())
            .or_insert(settings)
            .models
    };
    mappings.extend(
        models
            .iter()
            .map(|&(key, value)| (key.to_owned(), value.to_owned())),
    );
    providers
}
