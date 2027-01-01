//! API-key setup. Config/cache contain only provider, endpoint/region and an opaque vault reference.
use super::{plans::{self,PlanProvider},relay::{self,Kind},Account,Config,Provider,Snapshot};
use std::{path::PathBuf,sync::mpsc};

#[path="quota_vault.rs"]
mod vault;

#[derive(serde::Serialize,serde::Deserialize)]
struct NewApiUserToken {access_token:String,user_id:String}
pub fn new_api_user_id(account:&Account)->Option<String>{
    if account.provider!=Provider::NewApi{return None;}
    let stored=vault::load(account).ok()?;
    serde_json::from_str::<NewApiUserToken>(&stored).ok().map(|c|c.user_id)
}
pub fn custom_credentials(account:&Account)->Option<relay::script::Credential>{
    if account.provider!=Provider::RelayCustom{return None;}
    let mut credential:relay::script::Credential=serde_json::from_str(&vault::load(account).ok()?).ok()?;
    // 编辑时允许修改站点和脚本，只回填模板及用户 ID。
    credential.api_key.clear();
    credential.access_token.clear();
    Some(credential)
}

fn endpoint(provider:Provider,source:&str)->Result<String,String>{
    if provider==Provider::RelayUrl{return relay::balance_url(source);}
    if provider.relay(){return relay::validate_base_url(source);}
    match provider {
        Provider::DeepSeek|Provider::Vercel|Provider::Ai302|Provider::OpenCodeGo=>Ok(String::new()),
        Provider::OpenRouter=>match source {""|"key"=>Ok("key".into()),"account"=>Ok("account".into()),_=>Err("请选择 OpenRouter 密钥类型".into())},
        Provider::Moonshot|Provider::MiniMax|Provider::Glm=>match source {""|"cn"=>Ok("cn".into()),"global"=>Ok("global".into()),_=>Err("请选择中国区或国际区，密钥不会自动跨区重试".into())},
        _=>Err("该服务不使用此连接方式".into())
    }
}
fn plan(provider:Provider,source:&str)->Option<PlanProvider>{
    Some(match provider {
        Provider::OpenCodeGo=>PlanProvider::OpenCodeGo,
        Provider::MiniMax=>if source=="global"{PlanProvider::MiniMaxGlobal}else{PlanProvider::MiniMaxChina},
        Provider::Glm=>if source=="global"{PlanProvider::GlmGlobal}else{PlanProvider::GlmChina},
        _=>return None,
    })
}

pub fn preset_url(provider:Provider,source:&str)->Option<&'static str>{
    super::balances::endpoint(provider,source).or_else(||plan(provider,source).map(|p|p.endpoint()))
}

// 地址和备注会写入明文配置，站点返回的单位和名称还会进入额度缓存。
// 在首次联网前检查用户输入，在每次刷新后检查服务端是否回显了凭据。
fn protect_secret(provider:Provider,key:&str,source:&str,alias:&str,snapshot:Option<&Snapshot>)->Result<(),String>{
    let check=|secret:&str| {
        let secret=secret.trim();
        if secret.is_empty(){return Ok(());}
        if alias.contains(secret)||source.contains(secret){
            return Err("请勿把密钥写入站点地址或账号备注".into());
        }
        if let Some(q)=snapshot.and_then(|s|s.relay.as_ref()){
            if q.amounts.iter().any(|a|a.label.contains(secret)||a.unit.contains(secret)){
                return Err("余额接口返回了密钥，已拒绝显示和保存结果".into());
            }
        }
        Ok(())
    };
    match provider{
        Provider::RelayCustom=>{
            let c:relay::script::Credential=serde_json::from_str(key).map_err(|_|"查询脚本凭据无效")?;
            check(&c.api_key)?;
            check(&c.access_token)
        }
        Provider::NewApi if key.starts_with('{')=>{
            let c:NewApiUserToken=serde_json::from_str(key).map_err(|_|"用户 Token 凭据无效")?;
            check(&c.access_token)
        }
        _=>check(key)
    }
}

fn request(agent:&ureq::Agent,provider:Provider,source:&str,key:&str,cancel:Option<&std::sync::atomic::AtomicBool>)->Result<Snapshot,(String,u64)>{
    if cancel.is_some_and(|c|c.load(std::sync::atomic::Ordering::Acquire)){return Err(("已取消连接".into(),0));}
    let source=endpoint(provider,source).map_err(|e|(e,0))?;
    if let Some(p)=plan(provider,&source){return plans::request(agent,p,key);}
    match provider {
        Provider::DeepSeek|Provider::Moonshot|Provider::OpenRouter|Provider::Vercel|Provider::Ai302=>
            super::balances::request(agent,provider,&source,key),
        Provider::RelayUrl=>relay::request_balance_url(agent,&source,key,||cancel.is_some_and(|c|c.load(std::sync::atomic::Ordering::Acquire))),
        Provider::RelayCustom=>{
            let c:relay::script::Credential=serde_json::from_str(key).map_err(|_|("查询脚本凭据无效，请重新连接".into(),0))?;
            relay::script::request(agent,&source,&c,||cancel.is_some_and(|c|c.load(std::sync::atomic::Ordering::Acquire)))
        },
        Provider::NewApi if key.starts_with('{')=>{
            let c:NewApiUserToken=serde_json::from_str(key).map_err(|_|("用户 Token 凭据无效，请重新连接".into(),0))?;
            relay::request_new_api_user(agent,&source,&c.access_token,&c.user_id,||cancel.is_some_and(|c|c.load(std::sync::atomic::Ordering::Acquire)))
        },
        Provider::NewApi|Provider::OneApi|Provider::Sub2Api|Provider::RelayGeneral=>relay::request_cancellable(agent,match provider{Provider::NewApi=>Kind::NewApi,Provider::OneApi=>Kind::OneApi,Provider::RelayGeneral=>Kind::General,_=>Kind::Sub2Api},&source,key,||cancel.is_some_and(|c|c.load(std::sync::atomic::Ordering::Acquire))),
        _=>Err(("不支持的 API 服务".into(),0))
    }
}
fn journal_path()->PathBuf{crate::model::config_dir().join("ai-quota-vault-cleanup.json")}
fn journal_read()->Result<Vec<String>,String>{
    match std::fs::read(journal_path()){
        Ok(raw)=>serde_json::from_slice(&raw).map_err(|_|"凭据清理记录损坏，请先检查数据目录".into()),
        Err(e)if e.kind()==std::io::ErrorKind::NotFound=>Ok(vec![]),
        Err(_)=>Err("无法读取凭据清理记录".into())
    }
}
fn journal_save(slots:&[String])->Result<(),String>{
    let path=journal_path();if let Some(dir)=path.parent(){std::fs::create_dir_all(dir).map_err(|_|"无法创建凭据清理记录")?;}
    let raw=serde_json::to_vec(slots).map_err(|_|"无法生成凭据清理记录")?;
    crate::model::atomic_write(&path,&raw).map_err(|_|"无法安全保存凭据清理记录".into())
}
// Journal only opaque references BEFORE modifying vault/config, so every failure
// leaves enough information to retry without storing any secret outside the vault.
pub fn queue_cleanup(slot:&str)->Result<(),String>{
    if !vault::valid_slot(slot){return Ok(());}
    let mut slots=journal_read()?;if !slots.iter().any(|s|s==slot){slots.push(slot.into());journal_save(&slots)?;}Ok(())
}
fn retained_cleanup(slots:Vec<String>,active:&[&str],mut delete:impl FnMut(&str)->Result<(),String>)->Vec<String>{
    slots.into_iter().filter(|s|!active.contains(&s.as_str())&&delete(s).is_err()).collect()
}
fn persisted_active_slots(value:&serde_json::Value)->Result<Vec<String>,String>{
    let accounts=value["accounts"].as_array().ok_or("额度配置不完整，已暂停凭据清理")?;
    let mut active=Vec::new();
    for row in accounts{
        let provider=row["provider"].as_str().and_then(Provider::parse).ok_or("额度配置含未知账号，已暂停凭据清理")?;
        if row["id"].as_str().is_none()||row["alias"].as_str().is_none()||row["source"].as_str().is_none(){return Err("额度账号配置不完整，已暂停凭据清理".into());}
        if provider.api_key(){active.push(row["slot"].as_str().filter(|s|!s.is_empty()).ok_or("额度凭据引用缺失，已暂停清理")?.into());}
    }
    Ok(active)
}
pub fn cleanup_pending(config:&Config)->Result<(),String>{
    let slots=journal_read()?;if slots.is_empty(){return Ok(());}
    // Never interpret Config::load's recovery default as evidence of no accounts.
    let raw=std::fs::read(crate::model::config_dir().join("ai-quota.json")).map_err(|_|"无法确认已保存账号，已暂停凭据清理")?;
    let value=serde_json::from_slice(&raw).map_err(|_|"额度配置损坏，已暂停凭据清理")?;
    let persisted=persisted_active_slots(&value)?;
    let mut active:Vec<_>=config.accounts.iter().filter(|a|a.provider.api_key()).filter_map(|a|a.slot.as_deref()).collect();
    active.extend(persisted.iter().map(String::as_str));
    let retained=retained_cleanup(slots,&active,vault::delete);journal_save(&retained)?;
    if retained.is_empty(){Ok(())}else{Err("账号配置已保留，部分旧凭据尚未清理；下次启动会重试".into())}
}
pub fn fetch(agent:&ureq::Agent,account:&Account)->Result<Snapshot,(String,u64)>{
    let key=vault::load(account).map_err(|e|(e,0))?;
    let snapshot=request(agent,account.provider,&account.source.to_string_lossy(),&key,None)?;
    protect_secret(account.provider,&key,"","",Some(&snapshot)).map_err(|e|(e,0))?;
    Ok(snapshot)
}

// Validation never persists a credential. Closing the dialog drops this result and
// the key, even if the in-flight bounded HTTP request finishes afterwards.
pub struct Validated {provider:Provider,source:String,alias:String,key:String,snapshot:Snapshot}
pub struct Connected {pub provider:Provider,pub source:String,pub alias:String,pub slot:String,pub snapshot:Snapshot}
impl Validated {
    /// 单次查询在此消耗验证结果，既不创建凭据，也不写账号与缓存。
    pub fn into_snapshot(self)->Snapshot { self.snapshot }

    pub fn finish(self)->Result<Connected,String>{
        // A random reference prevents config files exposing a reusable key fingerprint.
        use ring::rand::SecureRandom;
        let mut bytes=[0u8;24];ring::rand::SystemRandom::new().fill(&mut bytes).map_err(|_|"无法生成安全凭据引用")?;
        let slot=bytes.iter().map(|b|format!("{b:02x}")).collect::<String>();
        let slot=if self.provider==Provider::RelayCustom{format!("script-{slot}")}else{slot};
        queue_cleanup(&slot)?;
        if let Err(error)=vault::save(&slot,self.provider,&self.source,&self.key){
            // 首次添加失败时可能还没有配置文件，直接撤销本次凭据的待清理标记。
            if let Ok(mut slots)=journal_read(){
                slots.retain(|s|s!=&slot);
                let _=journal_save(&slots);
            }
            return Err(error);
        }
        Ok(Connected{provider:self.provider,source:self.source,alias:self.alias,slot,snapshot:self.snapshot})
    }
}
static VALIDATING:std::sync::atomic::AtomicBool=std::sync::atomic::AtomicBool::new(false);
struct ValidationSlot;
impl Drop for ValidationSlot{fn drop(&mut self){VALIDATING.store(false,std::sync::atomic::Ordering::Release);}}
pub struct Connect {rx:mpsc::Receiver<Result<Validated,String>>,cancel:std::sync::Arc<std::sync::atomic::AtomicBool>,deadline:Option<std::time::Instant>}
impl Drop for Connect{fn drop(&mut self){self.cancel.store(true,std::sync::atomic::Ordering::Release);}}
impl Connect {
    #[cfg(test)]
    pub(crate) fn ready_test(snapshot:Snapshot)->Self{
        let(tx,rx)=mpsc::channel();
        tx.send(Ok(Validated{provider:Provider::DeepSeek,source:String::new(),alias:"DeepSeek".into(),key:"fixture-only".into(),snapshot})).ok().unwrap();
        Self{rx,cancel:Default::default(),deadline:None}
    }
    #[cfg(test)]
    pub(crate) fn pending_test()->(Self,std::sync::Arc<std::sync::atomic::AtomicBool>){
        let (_tx,rx)=mpsc::channel();let cancel=std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        (Self{rx,cancel:cancel.clone(),deadline:None},cancel)
    }
    pub fn start(provider:Provider,source:String,alias:String,key:String)->Self{
        Self::start_inner(provider,source,alias,key,false)
    }
    pub fn start_auto(source:String,alias:String,key:String)->Self{
        Self::start_inner(Provider::NewApi,source,alias,key,true)
    }
    pub fn start_new_api_user(source:String,alias:String,token:String,user_id:String)->Self{
        let credential=NewApiUserToken{access_token:token.trim().into(),user_id:user_id.trim().into()};
        Self::start(Provider::NewApi,source,alias,serde_json::to_string(&credential).unwrap())
    }
    pub fn start_custom(source:String,alias:String,credential:relay::script::Credential)->Self{
        Self::start(Provider::RelayCustom,source,alias,serde_json::to_string(&credential).unwrap())
    }
    fn start_inner(provider:Provider,source:String,alias:String,key:String,automatic:bool)->Self{
        let(tx,rx)=mpsc::channel();let cancel=std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));let worker_cancel=cancel.clone();
        let deadline=automatic.then(||std::time::Instant::now()+relay::AUTO_TIMEOUT);
        if VALIDATING.compare_exchange(false,true,std::sync::atomic::Ordering::AcqRel,std::sync::atomic::Ordering::Acquire).is_err(){let _=tx.send(Err("上次验证仍在结束，请稍后重试".into()));return Self{rx,cancel,deadline};}
        std::thread::spawn(move||{let _slot=ValidationSlot;
            let result=(||{
                let key=key.trim();if !(provider==Provider::RelayCustom||(provider==Provider::NewApi&&!automatic&&key.starts_with('{')))&&(key.is_empty()||key.len()>8192||key.chars().any(char::is_whitespace)||key.chars().any(char::is_control)){return Err("请输入有效的 API Key".into());}
                protect_secret(provider,key,&source,&alias,None)?;
                let source=endpoint(provider,&source)?;
                let (provider,snapshot)=if automatic{
                    let (kind,snapshot)=relay::detect_cancellable(super::http_agent_with_connect_timeout,&source,key,||worker_cancel.load(std::sync::atomic::Ordering::Acquire)).map_err(|e|e.0)?;
                    (match kind{Kind::NewApi=>Provider::NewApi,Kind::OneApi=>Provider::OneApi,Kind::Sub2Api=>Provider::Sub2Api,Kind::General=>Provider::RelayGeneral},snapshot)
                }else{(provider,request(&super::http_agent(),provider,&source,key,Some(&worker_cancel)).map_err(|e|e.0)?)};
                if worker_cancel.load(std::sync::atomic::Ordering::Acquire){return Err("已取消连接".into());}
                let alias=if alias.trim().is_empty(){if provider.relay(){url::Url::parse(&source).ok().and_then(|u|u.host_str().map(str::to_owned)).unwrap_or_else(||"中转站".into())}else{provider.name().into()}}else{alias.trim().to_owned()};
                protect_secret(provider,key,&source,&alias,Some(&snapshot))?;
                Ok(Validated{provider,source,alias,key:key.into(),snapshot})
            })();let _=tx.send(result);
        });Self{rx,cancel,deadline}
    }
    pub fn poll(&self)->Option<Result<Validated,String>>{
        if self.deadline.is_some_and(|d|std::time::Instant::now()>=d){self.cancel.store(true,std::sync::atomic::Ordering::Release);return Some(Err("自动识别超时，请稍后重试或在高级设置中手动选择".into()));}
        match self.rx.try_recv() {
            Ok(result)=>Some(result),
            Err(mpsc::TryRecvError::Empty)=>None,
            Err(mpsc::TryRecvError::Disconnected)=>Some(Err("额度查询意外中断，请重试".into())),
        }
    }
}
impl Config {
    pub fn connect_api(&mut self,connected:&Connected,target:Option<&str>)->Result<String,String>{
        if let Some(id)=target {
            let a=self.accounts.iter_mut().find(|a|a.id==id&&(a.provider==connected.provider||(a.provider.relay()&&connected.provider.relay())||(a.provider==Provider::ZCode&&connected.provider==Provider::Glm))).ok_or("原账号已移除，请重新添加")?;
            let legacy_zcode=a.provider==Provider::ZCode;
            if a.provider.api_key(){
                if let Some(slot)=&a.slot{queue_cleanup(slot)?;}
            }
            a.provider=connected.provider;a.source=PathBuf::from(&connected.source);a.slot=Some(connected.slot.clone());a.alias=connected.alias.clone();
            if !legacy_zcode && a.enabled{self.selected=id.into();}
            return Ok(id.into());
        }
        let id=format!("api-{}",connected.slot);self.selected=id.clone();
        self.accounts.push(Account{id:id.clone(),provider:connected.provider,alias:connected.alias.clone(),source:PathBuf::from(&connected.source),slot:Some(connected.slot.clone()),enabled:true,pinned:false});Ok(id)
    }
}
#[cfg(test)] mod tests {
    use super::*;
    #[test]
    fn explicit_reconnection_can_change_relay_template_and_keep_preferences(){
        let mut config=Config::default();config.accounts.push(Account{id:"original-relay".into(),provider:Provider::NewApi,alias:"原账号".into(),source:"https://relay.example".into(),slot:None,enabled:true,pinned:true});config.colors.insert("original-relay".into(),super::super::Accent::Gold);
        config.relay_icons.insert("original-relay".into(),super::super::RelayIcon::Layers);
        let connected=Connected{provider:Provider::RelayGeneral,source:"https://relay.example".into(),alias:"我的中转站".into(),slot:"synthetic-ref".into(),snapshot:Snapshot::default()};
        assert_eq!(config.connect_api(&connected,Some("original-relay")).unwrap(),"original-relay");assert_eq!(config.accounts[0].provider,Provider::RelayGeneral);assert!(config.accounts[0].pinned);assert_eq!(config.colors["original-relay"],super::super::Accent::Gold);
        assert_eq!(config.relay_icon(&config.accounts[0]),super::super::RelayIcon::Layers);
    }
    #[test]
    fn reconnect_zcode_with_glm_key_replaces_reference_and_retains_preferences(){
        let mut config=Config::default();
        config.accounts.push(Account{id:"legacy-zcode".into(),provider:Provider::ZCode,alias:"我的账号".into(),source:"synthetic/credentials.json".into(),slot:Some("legacy-account-id".into()),enabled:false,pinned:true});
        config.selected="another-account".into();config.colors.insert("legacy-zcode".into(),super::super::Accent::Gold);
        let connected=Connected{provider:Provider::Glm,source:"global".into(),alias:config.accounts[0].alias.clone(),slot:"synthetic-api-slot".into(),snapshot:Snapshot::default()};
        assert_eq!(config.connect_api(&connected,Some("legacy-zcode")).unwrap(),"legacy-zcode");
        let account=&config.accounts[0];
        assert_eq!(account.provider,Provider::Glm);assert_eq!(account.source,PathBuf::from("global"));assert_eq!(account.slot.as_deref(),Some("synthetic-api-slot"));
        assert_eq!(account.alias,"我的账号");assert!(account.pinned);assert!(!account.enabled);assert_eq!(config.colors["legacy-zcode"],super::super::Accent::Gold);
        assert_eq!(config.selected,"another-account");
    }
    #[test]
    fn new_api_user_token_reads_account_balance_instead_of_unlimited_key_quota(){
        let calls=std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));let history=calls.clone();
        let agent=ureq::AgentBuilder::new().redirects(0).middleware(move|request:ureq::Request,_:ureq::MiddlewareNext|{
            history.lock().unwrap().push(request.url().to_owned());
            let body=if request.url().ends_with("/api/user/self"){
                assert_eq!(request.header("Authorization"),Some("Bearer synthetic-user-token"));
                assert_eq!(request.header("New-Api-User"),Some("42"));
                r#"{"success":true,"data":{"id":42,"quota":550000,"used_quota":1000000}}"#
            }else{
                assert!(request.url().ends_with("/api/status"));assert!(request.header("Authorization").is_none());
                r#"{"success":true,"data":{"quota_per_unit":500000,"quota_display_type":"USD"}}"#
            };ureq::Response::new(200,"OK",body)
        }).build();
        let credential=serde_json::json!({"access_token":"synthetic-user-token","user_id":"42"}).to_string();
        let snapshot=request(&agent,Provider::NewApi,"https://relay.example/tenant",&credential,None).unwrap();
        assert!(snapshot.windows.is_empty());let q=snapshot.relay.unwrap();
        assert_eq!(q.compact(),"1.1 USD");assert_eq!(q.primary().unwrap().used,Some(2.0));
        assert_eq!(*calls.lock().unwrap(),["https://relay.example/tenant/api/user/self","https://relay.example/tenant/api/status"]);
    }
    #[test]
    fn addresses_notes_and_returned_fields_cannot_store_the_credential(){
        let token="fixture-test-token";
        let base=format!("https://relay.example/{token}/v1");
        let user=serde_json::json!({"access_token":token,"user_id":"42"}).to_string();
        let script=serde_json::json!({"api_key":"standalone-test-key","access_token":token,"script":"example","user_id":""}).to_string();
        let reflection=relay::script::parse_result(&serde_json::json!({"remaining":5,"planName":token}),"test").unwrap();
        for (provider,key) in [(Provider::RelayUrl,token),(Provider::NewApi,user.as_str()),(Provider::RelayCustom,script.as_str())] {
            assert!(!protect_secret(provider,key,&base,"",None).unwrap_err().contains(token));
            assert!(protect_secret(provider,key,"","work",Some(&reflection)).is_err());
            assert!(protect_secret(provider,key,"https://relay.example/v1","work",None).is_ok());
        }
        assert!(protect_secret(Provider::DeepSeek,token,"",token,None).is_err());
        assert!(protect_secret(Provider::RelayCustom,&script,"","standalone-test-key",None).is_err());
    }
    #[test]
    fn http_relay_detects_refreshes_and_keeps_credentials_on_the_chosen_server() {
        use std::{io::{BufRead, BufReader, Write}, net::TcpListener, time::Duration};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let observer = TcpListener::bind("127.0.0.1:0").unwrap();
        observer.set_nonblocking(true).unwrap();
        let origin = format!("http://localhost:{}",listener.local_addr().unwrap().port());
        let other = format!("http://{}",observer.local_addr().unwrap());
        let agent = ureq::AgentBuilder::new().proxy(ureq::Proxy::new(&other).unwrap())
            .timeout(Duration::from_secs(2)).build();
        let server = std::thread::spawn(move || {
            for (path, token, body) in [
                ("/tenant/user/balance", Some("fixture-key"), r#"{"balance":42,"unit":"USD"}"#),
                ("/tenant/user/balance", Some("fixture-key"), r#"{"balance":40,"unit":"USD"}"#),
                ("/v1/custom/balance/", Some("fixture-key"), r#"{"balance":38,"unit":"USD"}"#),
                ("/tenant/api/user/self", Some("fixture-token"), r#"{"success":true,"data":{"id":42,"quota":550000,"used_quota":1000000}}"#),
                ("/tenant/api/status", None, r#"{"success":true,"data":{"quota_per_unit":500000,"quota_display_type":"USD"}}"#),
                ("/tenant/user/balance", Some("fixture-key"), ""),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let mut lines = BufReader::new(&stream).lines().map(Result::unwrap);
                assert_eq!(lines.next().unwrap(), format!("GET {path} HTTP/1.1"));
                let headers = lines.take_while(|s| !s.is_empty()).collect::<Vec<_>>().join("\n").to_lowercase();
                if let Some(token) = token {
                    assert!(headers.contains(&format!("authorization: bearer {token}")));
                } else {
                    assert!(!headers.contains("authorization:"));
                }
                if token == Some("fixture-token") {assert!(headers.contains("new-api-user: 42"));}
                let status = if body.is_empty() {format!("302 Found\r\nLocation: {other}/elsewhere")} else {"200 OK".into()};
                write!(stream,"HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
        });
        let source = format!("{origin}/tenant/v1");
        let (kind, snapshot) = relay::detect_cancellable(|_|panic!("HTTP 必须直连"),&source,"fixture-key",||false).unwrap();
        assert_eq!(kind,Kind::General);
        assert_eq!(snapshot.relay.as_ref().unwrap().compact(),"42 USD");
        let slot = "f".repeat(48);
        vault::save(&slot,Provider::RelayGeneral,&source,"fixture-key").unwrap();
        let connected = Connected {provider:Provider::RelayGeneral,source:source.clone(),alias:"模拟站点".into(),slot:slot.clone(),snapshot};
        let mut config = Config::default();
        config.connect_api(&connected,None).unwrap();
        let mut account = config.accounts.remove(0);
        assert_eq!(fetch(&agent,&account).unwrap().relay.unwrap().compact(),"40 USD");
        account.source = source.replacen("http://","https://",1).into();
        assert!(vault::load(&account).is_err());
        vault::delete(&slot).unwrap();

        let full = format!("{origin}/v1/custom/balance/");
        assert_eq!(request(&agent,Provider::RelayUrl,&full,"fixture-key",None).unwrap().relay.unwrap().compact(),"38 USD");
        let token = r#"{"access_token":"fixture-token","user_id":"42"}"#;
        assert_eq!(request(&agent,Provider::NewApi,&source,token,None).unwrap().relay.unwrap().compact(),"1.1 USD");
        let failure = request(&agent,Provider::RelayGeneral,&source,"fixture-key",None).unwrap_err().0;
        assert!(failure.contains("重定向") && !failure.contains("fixture-key"));
        server.join().unwrap();
        assert_eq!(observer.accept().unwrap_err().kind(),std::io::ErrorKind::WouldBlock);
    }
    #[test]
    fn explicit_http_applies_only_to_custom_relays() {
        for host in ["localhost","127.0.0.1","[::1]","relay.example","10.3.2.1","192.168.1.1","[fd00::3]"] {
            let base=format!("http://{host}:8317/gateway");
            for p in [Provider::NewApi,Provider::OneApi,Provider::Sub2Api,Provider::RelayGeneral,Provider::RelayCustom] {
                assert_eq!(endpoint(p,&format!("{base}/")).unwrap(),base);
            }
            let url=format!("{base}/balance/");
            assert_eq!(endpoint(Provider::RelayUrl,&url).unwrap(), url);
        }
        for p in Provider::BALANCES {
            let Ok(source)=endpoint(p,"http://relay.example") else {continue;};
            assert!(preset_url(p,&source).unwrap().starts_with("https://"));
        }
        for bad in ["ftp://localhost","http://user@localhost","http://localhost/?x=1","http://localhost/#x","http:/localhost"] {
            assert!(endpoint(Provider::RelayCustom,bad).is_err(),"{bad}");
        }
    }
    #[test]
    fn expired_detection_discards_even_a_ready_success_and_cancels_the_worker(){
        let (tx,rx)=mpsc::channel();let cancel=std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        tx.send(Ok(Validated{provider:Provider::Sub2Api,source:"https://relay.example/prefix".into(),alias:"中转".into(),key:"synthetic".into(),snapshot:Snapshot::default()})).ok().unwrap();
        let connection=Connect{rx,cancel:cancel.clone(),deadline:Some(std::time::Instant::now())};
        assert!(connection.poll().unwrap().err().unwrap().contains("超时"));assert!(cancel.load(std::sync::atomic::Ordering::Acquire));
    }
    #[test] fn malformed_or_unknown_config_never_proves_a_key_orphaned(){
        for value in [serde_json::json!({}),serde_json::json!({"accounts":[{"provider":"MiniMax"}]}),serde_json::json!({"accounts":[{"id":"a","provider":"FutureProvider","alias":"a","source":"","slot":"keep"}]})]{assert!(persisted_active_slots(&value).is_err());}
        let value=serde_json::json!({"accounts":[{"id":"a","provider":"MiniMax","alias":"a","source":"cn","slot":"keep"}]});assert_eq!(persisted_active_slots(&value).unwrap(),vec!["keep"]);
    }
    #[test] fn overlapping_validation_is_rejected_without_spawning_a_request(){
        assert!(!VALIDATING.swap(true,std::sync::atomic::Ordering::AcqRel));let _guard=ValidationSlot;
        let connection=Connect::start(Provider::OpenCodeGo,String::new(),String::new(),"synthetic".into());
        assert!(connection.poll().unwrap().is_err());
    }
    #[test] fn cleanup_keeps_failed_refs_and_never_deletes_active_keys(){
        let mut calls=vec![];let left=retained_cleanup(vec!["active".into(),"failed".into(),"done".into()],&["active"],|s|{calls.push(s.to_owned());if s=="failed"{Err("vault failure".into())}else{Ok(())}});
        assert_eq!(calls,vec!["failed","done"]);assert_eq!(left,vec!["failed"]);
    }
    #[test] fn regions_are_explicit_and_never_guessed(){
        assert_eq!(endpoint(Provider::MiniMax,"").unwrap(),"cn");assert_eq!(endpoint(Provider::Glm,"global").unwrap(),"global");
        assert!(endpoint(Provider::Glm,"https://evil.example").is_err());assert!(endpoint(Provider::Kimi,"").is_err());
    }
    #[test] fn config_has_only_opaque_reference_and_endpoint(){
        let c=Connected{provider:Provider::NewApi,source:"https://relay.example".into(),alias:"测试".into(),slot:"random-reference".into(),snapshot:Snapshot::default()};
        let mut config=Config::default();let id=config.connect_api(&c,None).unwrap();
        let value=config.json();assert_eq!(value["accounts"][0]["slot"],"random-reference");assert_eq!(config.accounts[0].id,id);
        assert_eq!(Config::from_json(&value),config);
    }
}
