use simplemail_proto::{
    Result, smtp,
    transport::{Proxy, TIMEOUT},
};

#[tokio::main]
async fn main() -> Result<()> {
    let proxy = Proxy::from_url(&std::env::args().nth(1).unwrap_or_default())?;
    let mut smtp = smtp::connect("smtp.mail.me.com", 587, true, &proxy).await?;
    assert!(smtp.is_encrypted());
    tokio::time::timeout(TIMEOUT, smtp.quit()).await??;
    println!("smtp.mail.me.com:587: verified STARTTLS and encrypted EHLO/QUIT");
    Ok(())
}
