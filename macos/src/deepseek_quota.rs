//! DeepSeek 的多币种余额。
use super::Snapshot;
use serde_json::Value;

#[derive(Clone,Debug)]
#[derive(serde::Serialize,serde::Deserialize)]
pub struct Balance {pub currency:String,pub total:f64,pub granted:f64,pub topped_up:f64}
impl Balance {
    pub fn symbol(&self)->&str{if self.currency=="CNY"{"¥"}else{"$"}}
    pub fn full(&self,value:f64)->String{
        let raw=format!("{:.2}",value.abs());let (whole,decimal)=raw.split_once('.').unwrap();let mut grouped=String::new();
        for (i,ch) in whole.chars().enumerate(){if i>0&&(whole.len()-i)%3==0{grouped.push(',');}grouped.push(ch);}
        format!("{}{}{grouped}.{decimal}",self.symbol(),if value<0.0{"-"}else{""})
    }
    pub fn compact(&self,decimals:Option<u8>)->String{
        let n=self.total;let magnitude=n.abs();
        let (value,suffix)=if magnitude>=100_000_000.0{(n/100_000_000.0,"亿")}else if magnitude>=10_000.0{(n/10_000.0,"万")}else if magnitude>=1000.0{(n/1000.0,"k")}else{(n,"")};
        if let Some(digits)=decimals {
            // 从十进制文本截取，不让 0.29 乘 100 后的浮点误差少显示一分。
            let mut text=value.to_string();
            if let Some(dot)=text.find('.') {
                if value.abs()<0.0001 && value!=0.0 {return format!("{}{value:.3e}{suffix}",self.symbol());}
                let keep=if value.abs()<10f64.powi(-i32::from(digits)){4}else{digits};
                text.truncate(dot+1+usize::from(keep));
                text.truncate(text.trim_end_matches('0').trim_end_matches('.').len());
            }
            return format!("{}{text}{suffix}",self.symbol());
        }
        let digits=if suffix.is_empty(){if magnitude<100.0{1}else{0}}else if value.abs()<10.0{2}else{1};
        let factor=10f64.powi(digits);let text=format!("{:.*}",(digits as usize),(value*factor).trunc()/factor);
        let text=if text.contains('.') {text.trim_end_matches('0').trim_end_matches('.')}else{&text};
        format!("{}{text}{suffix}",self.symbol())
    }
}
#[derive(Clone,Debug)]
#[derive(serde::Serialize,serde::Deserialize)]
pub struct Wallet {pub available:bool,pub balances:Vec<Balance>}
impl Wallet {pub fn primary(&self)->&Balance{self.balances.iter().find(|b|b.currency=="CNY").unwrap_or(&self.balances[0])}}
pub fn parse(v:&Value)->Result<Snapshot,String>{
    let available=v["is_available"].as_bool().ok_or("余额响应缺少账户状态")?;
    let rows=v["balance_infos"].as_array().filter(|rows|!rows.is_empty()).ok_or("服务未返回余额")?;
    let mut balances=Vec::new();
    for row in rows{
        let currency=row["currency"].as_str().filter(|c|matches!(*c,"CNY"|"USD")).ok_or("暂不支持该余额币种")?;
        let amount=|key:&str|row[key].as_str().and_then(|s|s.parse::<f64>().ok()).filter(|n|n.is_finite()).ok_or_else(||"余额字段无效，请稍后刷新".to_string());
        if balances.iter().any(|b:&Balance|b.currency==currency){return Err("余额币种重复".into());}
        balances.push(Balance{currency:currency.into(),total:amount("total_balance")?,granted:amount("granted_balance")?,topped_up:amount("topped_up_balance")?});
    }
    Ok(Snapshot{wallet:Some(Wallet{available,balances}),at:chrono::Utc::now().timestamp(),..Default::default()})
}
#[cfg(test)]
mod tests {
    use super::*;use serde_json::json;
    #[test] fn pinned_balances_respect_precision_and_never_round_credit_up(){
        for (total, digits, text) in [(4.189,2,"¥4.18"),(100.99,0,"¥100"),(0.29,2,"¥0.29"),
                                    (-0.008,2,"¥-0.008"),(9876.54,2,"¥9.87k"),(100.0,4,"¥100")] {
            let amount=Balance{currency:"CNY".into(),total,granted:0.0,topped_up:total};
            assert_eq!(amount.compact(Some(digits)),text);
        }
    }
    #[test] fn deepseek_amounts_have_bounded_compact_labels(){for (total,want) in [(28.60,"¥28.6"),(999.0,"¥999"),(1280.5,"¥1.28k"),(12800.0,"¥1.28万"),(128000.0,"¥12.8万"),(9999.99,"¥9.99k"),(100000000.0,"¥1亿")] {let b=Balance{currency:"CNY".into(),total,granted:0.0,topped_up:total};assert_eq!(b.compact(None),want);if total==12800.0{assert_eq!(b.full(total),"¥12,800.00");}}}
    #[test] fn deepseek_requires_valid_amounts_and_preserves_currency(){let mut v=json!({"is_available":false,"balance_infos":[{"currency":"USD","total_balance":"0.0001","granted_balance":"0","topped_up_balance":"0.0001"}]});let s=parse(&v).unwrap();let w=s.wallet.unwrap();assert!(!w.available);assert_eq!(w.primary().currency,"USD");assert_eq!(w.primary().total,0.0001);v["balance_infos"][0]["total_balance"]=json!("NaN");assert!(parse(&v).is_err());assert!(parse(&json!({"is_available":true,"balance_infos":[]})).is_err());}
}
