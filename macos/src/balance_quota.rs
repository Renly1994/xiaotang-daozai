//! 预设余额只访问所选服务的只读端点。不用聊天请求验证 Key，不自动切换地区或权限。
use super::{
    deepseek,
    relay::{Amount, Quota, Scope},
    Provider, Snapshot,
};
use serde_json::Value;
use std::io::Read;

pub fn endpoint(provider: Provider, source: &str) -> Option<&'static str> {
    use Provider::*;
    Some(match (provider, source) {
        (DeepSeek, _) => "https://api.deepseek.com/user/balance",
        (Moonshot, "cn" | "") => "https://api.moonshot.cn/v1/users/me/balance",
        (Moonshot, "global") => "https://api.moonshot.ai/v1/users/me/balance",
        (OpenRouter, "key" | "") => "https://openrouter.ai/api/v1/key",
        (OpenRouter, "account") => "https://openrouter.ai/api/v1/credits",
        (Vercel, _) => "https://ai-gateway.vercel.sh/v1/credits",
        (Ai302, _) => "https://api.302.ai/dashboard/balance",
        _ => return None,
    })
}

fn response_error(status: u16) -> (String, u64) {
    match status {
        300..=399 => ("余额接口要求重定向，已停止以保护 API Key".into(), 0),
        401 => ("认证失败（401），请核对密钥和地区后重试".into(), 0),
        403 => ("查询被拒绝（403），请检查余额查询权限".into(), 60),
        429 => ("请求过于频繁，稍后自动重试".into(), 180),
        _ => (format!("余额服务暂不可用（{status}），请稍后重试"), 30),
    }
}

pub fn request(
    agent: &ureq::Agent,
    provider: Provider,
    source: &str,
    key: &str,
) -> Result<Snapshot, (String, u64)> {
    let url = endpoint(provider, source).ok_or(("未知余额服务或地区".into(), 0))?;
    if key.is_empty() || key.len() > 8192 || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(("请输入有效的 API Key".into(), 0));
    }
    let response = agent
        .get(url)
        .set("Authorization", &format!("Bearer {key}"))
        .set("Accept", "application/json")
        .call()
        .map_err(|err| match err {
            ureq::Error::Status(status, _) => response_error(status),
            _ => ("余额查询失败，请检查网络或代理".into(), 30),
        })?;
    if !(200..300).contains(&response.status()) {
        return Err(response_error(response.status()));
    }
    const MAX: u64 = 1024 * 1024;
    let mut body = Vec::new();
    response
        .into_reader()
        .take(MAX + 1)
        .read_to_end(&mut body)
        .map_err(|_| ("读取余额失败".into(), 30))?;
    if body.len() as u64 > MAX {
        return Err(("余额响应过大".into(), 60));
    }
    let v = serde_json::from_slice(&body).map_err(|_| ("余额接口未返回有效 JSON".into(), 30))?;
    parse(provider, source, &v).map_err(|e| (e, 30))
}

fn number(value: &Value) -> Result<f64, String> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|n| n.is_finite())
        .ok_or_else(|| "未返回有效的余额数字，请检查密钥权限".into())
}

fn parse(provider: Provider, source: &str, v: &Value) -> Result<Snapshot, String> {
    if !v["error"].is_null()
        || v["success"] == false
        || !matches!(v.get("code"), None | Some(Value::Null))
            && !matches!(v["code"].as_i64(), Some(0 | 200))
            && !matches!(v["code"].as_str(), Some("0" | "200"))
    {
        return Err("服务拒绝查询，请核对密钥及余额权限".into());
    }
    let data = &v["data"];
    let mut used = None;
    let mut scope = Scope::Account;
    let mut label = "账户余额";
    let (value, unit) = match provider {
        Provider::DeepSeek => return deepseek::parse(v),
        Provider::Moonshot => {
            let currency = match data["currency"].as_str() {
                Some("CNY" | "RMB") => "CNY",
                Some("USD") => "USD",
                None => {
                    if source == "global" {
                        "USD"
                    } else {
                        "CNY"
                    }
                }
                _ => return Err("未识别的 Kimi 余额币种".into()),
            };
            (number(&data["available_balance"])?, currency)
        }
        Provider::Ai302 => (number(&data["balance"])?, "PTC"),
        Provider::Vercel => {
            used = number(&v["total_used"]).ok();
            (number(&v["balance"])?, "USD")
        }
        Provider::OpenRouter if source == "account" => {
            let total = number(&data["total_credits"])?;
            let spent = number(&data["total_usage"])?;
            used = Some(spent);
            (total - spent, "USD")
        }
        Provider::OpenRouter => {
            // 普通 Key 的限额与整个账户的余额不是同一个值。
            if data["limit_remaining"].is_null() {
                return Err("该 Key 未返回剩余额度。查询账户余额请选择管理 Key。".into());
            }
            scope = Scope::Reported;
            label = "Key 剩余额度";
            (number(&data["limit_remaining"])?, "USD")
        }
        _ => return Err("未知的余额服务".into()),
    };
    if !value.is_finite() {
        return Err("余额数字超出范围".into());
    }
    let amount = Amount {
        scope,
        label: label.into(),
        unit: unit.into(),
        remaining: Some(value),
        limit: None,
        used,
        unlimited: false,
    };
    let relay = Quota {
        source: provider.name().into(),
        amounts: vec![amount],
        expires_at: None,
    };
    Ok(Snapshot {
        relay: Some(relay),
        at: chrono::Utc::now().timestamp(),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn preset_keys_use_read_only_endpoints_without_region_fallback() {
        use Provider::*;
        for (provider, source, url, payload, expected) in [
            (
                Moonshot,
                "cn",
                "https://api.moonshot.cn/v1/users/me/balance",
                json!({"code":0,"data":{"available_balance":0}}),
                "0 CNY",
            ),
            (
                Moonshot,
                "global",
                "https://api.moonshot.ai/v1/users/me/balance",
                json!({"data":{"available_balance":"1.2"}}),
                "1.2 USD",
            ),
            (
                OpenRouter,
                "key",
                "https://openrouter.ai/api/v1/key",
                json!({"data":{"limit_remaining":4.75,"usage":1.0}}),
                "4.75 USD",
            ),
            (
                OpenRouter,
                "account",
                "https://openrouter.ai/api/v1/credits",
                json!({"data":{"total_credits":8.0,"total_usage":3.0}}),
                "5 USD",
            ),
            (
                Vercel,
                "",
                "https://ai-gateway.vercel.sh/v1/credits",
                json!({"balance":"-1.25","total_used":"24"}),
                "-1.25 USD",
            ),
            (
                Ai302,
                "",
                "https://api.302.ai/dashboard/balance",
                json!({"data":{"balance":"1.01"}}),
                "1.01 PTC",
            ),
            (
                DeepSeek,
                "",
                "https://api.deepseek.com/user/balance",
                json!({"is_available":true,"balance_infos":[{"currency":"CNY","total_balance":"14.50","granted_balance":"4.50","topped_up_balance":"10"}]}),
                "¥14.50",
            ),
        ] {
            let agent = ureq::AgentBuilder::new()
                .redirects(0)
                .middleware(move |req: ureq::Request, _: ureq::MiddlewareNext| {
                    assert_eq!(req.method(), "GET");
                    assert_eq!(req.url(), url);
                    assert_eq!(req.header("Authorization"), Some("Bearer synthetic"));
                    ureq::Response::new(200, "OK", &payload.to_string())
                })
                .build();
            let s = request(&agent, provider, source, "synthetic").unwrap();
            let amount = if let Some(w) = s.wallet {
                w.primary().full(w.primary().total)
            } else {
                s.relay.unwrap().compact()
            };
            assert_eq!(amount, expected);
        }
    }

    #[test]
    fn errors_never_look_like_balances_or_echo_secrets() {
        for payload in [
            json!({}),
            json!({"data":{"limit_remaining":null}}),
            json!({"data":{"limit_remaining":"NaN"}}),
            json!({"error":"synthetic","data":{"limit_remaining":12}}),
        ] {
            assert!(!parse(Provider::OpenRouter, "key", &payload)
                .err()
                .unwrap()
                .contains("synthetic"));
        }
        assert!(parse(
            Provider::Moonshot,
            "cn",
            &json!({"code":401,"data":{"available_balance":42}})
        )
        .is_err());
        let agent = ureq::AgentBuilder::new()
            .middleware(|_: ureq::Request, _: ureq::MiddlewareNext| {
                ureq::Response::new(302, "Found", "synthetic")
            })
            .build();
        assert!(!request(&agent, Provider::DeepSeek, "", "synthetic")
            .err()
            .unwrap()
            .0
            .contains("synthetic"));
        assert!(response_error(401).0.contains("401"));
        assert!(response_error(403).0.contains("403"));
        assert_eq!(response_error(429).1, 180);
        assert!(response_error(503).0.contains("503"));
    }
}
