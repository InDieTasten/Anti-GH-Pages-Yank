//! DNS resolution with hickory: walks the CNAME chain hop by hop (so a dangling chain is still visible) and
//! collects the A/AAAA addresses. Transport failures become an rcode (TIMEOUT/ERROR), never a "target".
use std::net::IpAddr;
use std::time::Duration;

use hickory_resolver::TokioResolver;
use hickory_resolver::config::{CLOUDFLARE, GOOGLE, NameServerConfig, QUAD9, ResolverConfig};
use hickory_resolver::net::NetError;
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::proto::op::ResponseCode;
use hickory_resolver::proto::rr::{RData, RecordType};

use crate::classify::{self, Rcode};

const MAX_CHAIN: usize = 10;

pub struct Dns {
    resolver: TokioResolver,
}

impl Dns {
    pub fn new(spec: &str) -> anyhow::Result<Self> {
        let spec = spec.trim().to_ascii_lowercase();
        let mut builder = match spec.as_str() {
            "system" => TokioResolver::builder_tokio()?,
            _ => {
                let config = match spec.as_str() {
                    "" | "cloudflare" => ResolverConfig::udp_and_tcp(&CLOUDFLARE),
                    "google" => ResolverConfig::udp_and_tcp(&GOOGLE),
                    "quad9" => ResolverConfig::udp_and_tcp(&QUAD9),
                    list => {
                        let servers = list
                            .split(',')
                            .map(|s| {
                                s.trim()
                                    .parse::<IpAddr>()
                                    .map(NameServerConfig::udp_and_tcp)
                            })
                            .collect::<Result<Vec<_>, _>>()
                            .map_err(|e| anyhow::anyhow!("DNS_RESOLVERS: {e}"))?;
                        ResolverConfig::from_parts(None, vec![], servers)
                    }
                };
                TokioResolver::builder_with_config(config, TokioRuntimeProvider::default())
            }
        };
        let opts = builder.options_mut();
        opts.timeout = Duration::from_secs(5);
        opts.attempts = 2;
        opts.cache_size = 0;
        opts.preserve_intermediates = true;
        opts.ndots = 0;
        Ok(Self {
            resolver: builder.build()?,
        })
    }

    pub async fn resolve(&self, domain: &str) -> (classify::Dns, Option<String>) {
        let fqdn = format!("{}.", domain.trim_end_matches('.'));
        let mut chain: Vec<String> = vec![];
        let mut current = fqdn.clone();
        let mut error = None;

        // 1. the CNAME chain, one hop at a time
        let mut rcode = Rcode::NoError;
        let mut final_rcode = Some(Rcode::NoError);
        for hop in 0..MAX_CHAIN {
            match self
                .resolver
                .lookup(current.as_str(), RecordType::CNAME)
                .await
            {
                Ok(lookup) => {
                    let next = lookup.answers().iter().find_map(|r| match &r.data {
                        RData::CNAME(c) if r.name.to_ascii().eq_ignore_ascii_case(&current) => {
                            Some(c.0.to_ascii())
                        }
                        _ => None,
                    });
                    match next {
                        Some(n) if !chain.contains(&n) => {
                            chain.push(n.clone());
                            current = n;
                        }
                        _ => break,
                    }
                }
                Err(e) => {
                    let code = rcode_of(&e);
                    if hop == 0 {
                        rcode = code;
                        if code != Rcode::NoError {
                            error = (!code.is_definite()).then(|| e.to_string());
                        }
                    }
                    final_rcode = Some(code);
                    break;
                }
            }
        }

        // 2. addresses of the name (the resolver follows the chain itself)
        let mut addrs = vec![];
        if rcode == Rcode::NoError {
            for rt in [RecordType::A, RecordType::AAAA] {
                match self.resolver.lookup(fqdn.as_str(), rt).await {
                    Ok(lookup) => {
                        addrs.extend(lookup.answers().iter().filter_map(|r| match &r.data {
                            RData::A(a) => Some(IpAddr::V4(a.0)),
                            RData::AAAA(a) => Some(IpAddr::V6(a.0)),
                            _ => None,
                        }))
                    }
                    Err(e) => {
                        let code = rcode_of(&e);
                        if !chain.is_empty() && code == Rcode::NxDomain {
                            final_rcode = Some(Rcode::NxDomain);
                        } else if !code.is_definite() && error.is_none() {
                            error = Some(e.to_string());
                        }
                    }
                }
            }
        }
        addrs.sort();
        addrs.dedup();
        if rcode == Rcode::NoError && addrs.is_empty() && chain.is_empty() && error.is_some() {
            // nothing definite at all: report the failure instead of "no records"
            rcode = Rcode::Error;
        }
        (
            classify::Dns {
                rcode,
                cname_chain: chain,
                final_rcode,
                addrs,
            },
            error,
        )
    }
}

fn rcode_of(e: &NetError) -> Rcode {
    if e.is_nx_domain() {
        return Rcode::NxDomain;
    }
    if e.is_no_records_found() {
        return Rcode::NoError;
    }
    match e {
        NetError::Timeout => Rcode::Timeout,
        NetError::Dns(hickory_resolver::net::DnsError::ResponseCode(code)) => match *code {
            ResponseCode::ServFail => Rcode::ServFail,
            ResponseCode::Refused => Rcode::Refused,
            ResponseCode::NXDomain => Rcode::NxDomain,
            _ => Rcode::Error,
        },
        _ => {
            let s = e.to_string().to_ascii_lowercase();
            if s.contains("timed out") || s.contains("timeout") {
                Rcode::Timeout
            } else {
                Rcode::Error
            }
        }
    }
}
