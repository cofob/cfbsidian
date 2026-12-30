use std::{net::SocketAddr, sync::Arc, time::Duration};

use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt, stream::BoxStream};
use reqwest::{
    Client, ClientBuilder,
    dns::{Addrs, Name, Resolve, Resolving},
    redirect::Policy,
};
use url::Url;

use crate::{
    error::{Error, Result, bad},
    fetch::is_public,
};

/// A download from another server.
pub type Download = BoxStream<'static, Result<Bytes>>;

/// Certificate authorities in the binary, so that it also works in an empty container.
pub fn builder() -> ClientBuilder {
    let roots =
        webpki_root_certs::TLS_SERVER_ROOT_CERTS.iter().filter_map(|der| reqwest::Certificate::from_der(der).ok());
    Client::builder()
        .tls_certs_only(roots)
        .user_agent(concat!("cfbsidian/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(5))
        .redirect(Policy::none())
}

#[derive(Clone)]
pub struct Http {
    /// For the identity provider, which the configuration names.
    provider: Client,
    /// For all other addresses.
    public: Client,
}

impl Http {
    pub fn new() -> anyhow::Result<Self> {
        Ok(Self {
            provider: builder().timeout(Duration::from_secs(10)).build()?,
            public: builder().no_proxy().dns_resolver(Arc::new(PublicResolver)).build()?,
        })
    }

    /// Sends a request to the identity provider.
    pub async fn send(&self, request: http::Request<Vec<u8>>) -> anyhow::Result<http::Response<Vec<u8>>> {
        let response = self.provider.execute(request.try_into()?).await?;
        let mut builder = http::Response::builder().status(response.status());
        for (name, value) in response.headers() {
            builder = builder.header(name, value);
        }
        Ok(builder.body(response.bytes().await?.to_vec())?)
    }

    pub async fn download(&self, url: &Url, timeout: Duration) -> Result<Download> {
        let response = match self.public.get(url.clone()).timeout(timeout).send().await {
            Ok(response) if response.status().is_success() => response,
            Ok(response) => return bad(format!("{url} answered with status {}", response.status())),
            Err(error) => {
                tracing::info!("cannot load {url}: {error:?}");
                return bad(format!("Cannot load {url}"));
            }
        };
        let content = response.bytes_stream();
        Ok(content.map_err(|error| Error::BadRequest(format!("The download stopped: {error}"))).boxed())
    }
}

struct PublicResolver;

impl Resolve for PublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found: Vec<SocketAddr> =
                tokio::net::lookup_host((name.as_str(), 0)).await?.filter(|address| is_public(address.ip())).collect();
            if found.is_empty() {
                return Err("the host has no public address".into());
            }
            Ok(Box::new(found.into_iter()) as Addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn names_of_private_hosts_do_not_resolve() {
        assert!(PublicResolver.resolve("localhost".parse().unwrap()).await.is_err());
    }
}
