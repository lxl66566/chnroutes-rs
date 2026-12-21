use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use futures_util::{StreamExt, stream};
use ipnet::IpNet;
use log::{error, info, warn};
use net_route::{Handle, Route};

use crate::error::{RouteOpError, handle_init_error};

/// Maximum number of route table operations in flight at once.
const MAX_CONCURRENT_ROUTE_OPS: usize = 64;

/// Main routing table id, matching `RT_TABLE_MAIN`.
const MAIN_ROUTE_TABLE: u8 = 254;

type RouteResult<T> = Result<T, RouteOpError>;

/// The kind of a route table operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RouteAction {
    Add,
    Delete,
}

impl RouteAction {
    fn verb(self) -> &'static str {
        match self {
            Self::Add => "Adding",
            Self::Delete => "Removing",
        }
    }

    /// Already-satisfied entries are idempotent no-ops, not real failures.
    fn is_ignorable(self, err: &RouteOpError) -> bool {
        matches!(
            (self, err),
            (Self::Add, RouteOpError::RouteAlreadyExistsError)
                | (Self::Delete, RouteOpError::RouteNotFoundError)
        )
    }
}

/// The subset of a routing table entry used to pick default routes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RouteEntry {
    destination: IpAddr,
    prefix: u8,
    gateway: Option<IpAddr>,
    ifindex: Option<u32>,
    metric: Option<u32>,
    table: Option<u8>,
}

impl From<&Route> for RouteEntry {
    fn from(route: &Route) -> Self {
        Self {
            destination: route.destination,
            prefix: route.prefix,
            gateway: route.gateway,
            ifindex: route.ifindex,
            metric: {
                #[cfg(any(target_os = "windows", target_os = "linux"))]
                {
                    route.metric
                }
                #[cfg(not(any(target_os = "windows", target_os = "linux")))]
                {
                    None
                }
            },
            table: {
                #[cfg(target_os = "linux")]
                {
                    Some(route.table)
                }
                #[cfg(not(target_os = "linux"))]
                {
                    None
                }
            },
        }
    }
}

#[cfg(target_os = "linux")]
impl RouteEntry {
    fn from_message(message: &rtnetlink::packet_route::route::RouteMessage) -> Self {
        use rtnetlink::packet_route::{
            AddressFamily,
            route::{RouteAddress, RouteAttribute},
        };

        let mut destination = None;
        let mut gateway = None;
        let mut ifindex = None;
        let mut metric = None;
        for attribute in &message.attributes {
            match attribute {
                RouteAttribute::Destination(RouteAddress::Inet(address)) => {
                    destination = Some(IpAddr::from(*address));
                },
                RouteAttribute::Destination(RouteAddress::Inet6(address)) => {
                    destination = Some(IpAddr::from(*address));
                },
                RouteAttribute::Gateway(RouteAddress::Inet(address)) => {
                    gateway = Some(IpAddr::from(*address));
                },
                RouteAttribute::Gateway(RouteAddress::Inet6(address)) => {
                    gateway = Some(IpAddr::from(*address));
                },
                RouteAttribute::Oif(index) => ifindex = Some(*index),
                RouteAttribute::Priority(priority) => metric = Some(*priority),
                _ => {},
            }
        }
        let destination = destination.unwrap_or_else(|| match message.header.address_family {
            AddressFamily::Inet6 => IpAddr::from(Ipv6Addr::UNSPECIFIED),
            _ => IpAddr::from(Ipv4Addr::UNSPECIFIED),
        });
        Self {
            destination,
            prefix: message.header.destination_prefix_length,
            gateway,
            ifindex,
            metric,
            table: Some(message.header.table),
        }
    }
}

/// Whether a route entry is a default route with a usable gateway.
fn is_default_route(entry: &RouteEntry) -> bool {
    entry.destination.is_unspecified()
        && entry.prefix == 0
        && entry.table.is_none_or(|table| table == MAIN_ROUTE_TABLE)
        && entry.ifindex.is_some()
        && matches!(entry.gateway, Some(gateway) if !gateway.is_unspecified())
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct DefaultRouteSelection {
    ifindex: Option<u32>,
    v4: Option<Ipv4Addr>,
    v6: Option<Ipv6Addr>,
}

/// Pick the default interface and gateways from route table entries.
///
/// Entries outside the main table, with an unspecified gateway, with a
/// non-zero prefix, or without an interface index are ignored. The lowest
/// metric wins; ties keep the first entry in table order.
fn select_default_routes(entries: &[RouteEntry]) -> DefaultRouteSelection {
    let mut chosen: Option<(u32, u32)> = None;
    for entry in entries.iter().filter(|entry| is_default_route(entry)) {
        let Some(ifindex) = entry.ifindex else {
            continue;
        };
        let metric = entry.metric.unwrap_or(0);
        match chosen {
            Some((_, best)) if best <= metric => {},
            _ => chosen = Some((ifindex, metric)),
        }
    }
    let Some((ifindex, _)) = chosen else {
        return DefaultRouteSelection::default();
    };

    let mut v4: Option<(u32, Ipv4Addr)> = None;
    let mut v6: Option<(u32, Ipv6Addr)> = None;
    for entry in entries
        .iter()
        .filter(|entry| is_default_route(entry) && entry.ifindex == Some(ifindex))
    {
        let metric = entry.metric.unwrap_or(0);
        match entry.gateway {
            Some(IpAddr::V4(gateway)) if v4.is_none_or(|(best, _)| metric < best) => {
                v4 = Some((metric, gateway));
            },
            Some(IpAddr::V6(gateway)) if v6.is_none_or(|(best, _)| metric < best) => {
                v6 = Some((metric, gateway));
            },
            _ => {},
        }
    }
    DefaultRouteSelection {
        ifindex: Some(ifindex),
        v4: v4.map(|(_, gateway)| gateway),
        v6: v6.map(|(_, gateway)| gateway),
    }
}

/// Gateway address used for a destination family.
fn gateway_for(gateways: (Option<Ipv4Addr>, Option<Ipv6Addr>), is_ipv4: bool) -> Option<IpAddr> {
    let (v4, v6) = gateways;
    if is_ipv4 {
        v4.map(IpAddr::from)
    } else {
        let v6_gateway = v6.map(IpAddr::from);
        #[cfg(windows)]
        {
            // Windows accepts an IPv4 next hop for IPv6 routes installed by some VPN clients.
            v6_gateway.or_else(|| v4.map(IpAddr::from))
        }
        #[cfg(not(windows))]
        {
            v6_gateway
        }
    }
}

/// Index of the route table entry matching a destination prefix, preferring
/// the default interface when it is known.
#[cfg(any(not(target_os = "linux"), test))]
fn find_route_index(routes: &[Route], route: &IpNet, ifindex: Option<u32>) -> Option<usize> {
    let mut fallback = None;
    for (index, candidate) in routes.iter().enumerate() {
        if candidate.destination != route.addr() || candidate.prefix != route.prefix_len() {
            continue;
        }
        if ifindex.is_some() && candidate.ifindex == ifindex {
            return Some(index);
        }
        if fallback.is_none() {
            fallback = Some(index);
        }
    }
    fallback
}

/// Get default gateway ipv4 and ipv6 of the system default interface.
pub async fn get_gateway(handle: &Handle) -> RouteResult<(Option<Ipv4Addr>, Option<Ipv6Addr>)> {
    #[cfg(target_os = "linux")]
    {
        let _ = handle;
        let engine = LinuxEngine::new()?;
        let entries = engine.list_main_routes().await?;
        let selection = select_default_routes(&entries);
        Ok((selection.v4, selection.v6))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let entries: Vec<RouteEntry> = handle.list().await?.iter().map(RouteEntry::from).collect();
        let selection = select_default_routes(&entries);
        Ok((selection.v4, selection.v6))
    }
}

#[cfg(target_os = "linux")]
struct LinuxEngine {
    connection: tokio::task::JoinHandle<()>,
    handle: rtnetlink::Handle,
}

#[cfg(target_os = "linux")]
impl LinuxEngine {
    fn new() -> RouteResult<Self> {
        let (connection, handle, _messages) =
            rtnetlink::new_connection_with_strict_check().map_err(handle_init_error)?;
        Ok(Self {
            handle,
            connection: tokio::spawn(connection),
        })
    }

    async fn list_main_routes(&self) -> RouteResult<Vec<RouteEntry>> {
        use rtnetlink::{
            RouteMessageBuilder,
            packet_route::route::{RouteProtocol, RouteScope, RouteType},
        };

        let queries = [
            RouteMessageBuilder::<Ipv4Addr>::new()
                .table_id(u32::from(MAIN_ROUTE_TABLE))
                .protocol(RouteProtocol::Unspec)
                .scope(RouteScope::Universe)
                .kind(RouteType::Unspec)
                .build(),
            RouteMessageBuilder::<Ipv6Addr>::new()
                .table_id(u32::from(MAIN_ROUTE_TABLE))
                .protocol(RouteProtocol::Unspec)
                .scope(RouteScope::Universe)
                .kind(RouteType::Unspec)
                .build(),
        ];
        let mut entries = Vec::new();
        for query in queries {
            let mut stream = self.handle.route().get(query).execute();
            while let Some(message) = stream.next().await {
                let message = message.map_err(|err| RouteOpError::OpError(netlink_to_io(err)))?;
                entries.push(RouteEntry::from_message(&message));
            }
        }
        Ok(entries)
    }
}

#[cfg(target_os = "linux")]
impl Drop for LinuxEngine {
    fn drop(&mut self) {
        self.connection.abort();
    }
}

#[cfg(target_os = "linux")]
fn netlink_to_io(err: rtnetlink::Error) -> std::io::Error {
    match err {
        rtnetlink::Error::NetlinkError(err) => err.to_io(),
        other => std::io::Error::other(other),
    }
}

#[cfg(target_os = "linux")]
async fn linux_add_route(
    handle: &rtnetlink::Handle,
    route: &IpNet,
    gateway: IpAddr,
    ifindex: Option<u32>,
) -> RouteResult<()> {
    use rtnetlink::RouteMessageBuilder;

    let message = match (route, gateway) {
        (IpNet::V4(net), IpAddr::V4(gateway)) => {
            let mut builder = RouteMessageBuilder::<Ipv4Addr>::new()
                .table_id(u32::from(MAIN_ROUTE_TABLE))
                .destination_prefix(net.addr(), net.prefix_len())
                .gateway(gateway);
            if let Some(ifindex) = ifindex {
                builder = builder.output_interface(ifindex);
            }
            builder.build()
        },
        (IpNet::V6(net), IpAddr::V6(gateway)) => {
            let mut builder = RouteMessageBuilder::<Ipv6Addr>::new()
                .table_id(u32::from(MAIN_ROUTE_TABLE))
                .destination_prefix(net.addr(), net.prefix_len())
                .gateway(gateway);
            if let Some(ifindex) = ifindex {
                builder = builder.output_interface(ifindex);
            }
            builder.build()
        },
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "gateway address family does not match destination",
            )
            .into());
        },
    };
    handle
        .route()
        .add(message)
        .execute()
        .await
        .map_err(netlink_to_io)
        .map_err(classify_add_error)
}

#[cfg(target_os = "linux")]
async fn linux_delete_route(
    handle: &rtnetlink::Handle,
    route: &IpNet,
    gateway: Option<IpAddr>,
    ifindex: Option<u32>,
) -> RouteResult<()> {
    use rtnetlink::packet_route::{
        AddressFamily,
        route::{
            RouteAddress, RouteAttribute, RouteHeader, RouteMessage, RouteProtocol, RouteScope,
            RouteType,
        },
    };

    let mut message = RouteMessage::default();
    message.header.destination_prefix_length = route.prefix_len();
    message.header.table = RouteHeader::RT_TABLE_MAIN;
    message.header.protocol = RouteProtocol::Unspec;
    message.header.scope = RouteScope::NoWhere;
    message.header.kind = RouteType::Unspec;
    match route {
        IpNet::V4(net) => {
            message.header.address_family = AddressFamily::Inet;
            message
                .attributes
                .push(RouteAttribute::Destination(RouteAddress::Inet(net.addr())));
            if let Some(IpAddr::V4(gateway)) = gateway {
                message
                    .attributes
                    .push(RouteAttribute::Gateway(RouteAddress::Inet(gateway)));
            }
        },
        IpNet::V6(net) => {
            message.header.address_family = AddressFamily::Inet6;
            message
                .attributes
                .push(RouteAttribute::Destination(RouteAddress::Inet6(net.addr())));
            if let Some(IpAddr::V6(gateway)) = gateway {
                message
                    .attributes
                    .push(RouteAttribute::Gateway(RouteAddress::Inet6(gateway)));
            }
        },
    }
    if let Some(ifindex) = ifindex {
        message.attributes.push(RouteAttribute::Oif(ifindex));
    }
    handle
        .route()
        .del(message)
        .execute()
        .await
        .map_err(netlink_to_io)
        .map_err(classify_delete_error)
}

/// Build a Linux context and resolve the default route selection.
#[cfg(target_os = "linux")]
async fn linux_context<'a>(action: RouteAction) -> RouteResult<RouteContext<'a>> {
    let engine = LinuxEngine::new()?;
    let entries = match action {
        RouteAction::Add => engine.list_main_routes().await?,
        RouteAction::Delete => match engine.list_main_routes().await {
            Ok(entries) => entries,
            Err(err) => {
                warn!("Failed to read the route table while preparing deletions: {err}");
                Vec::new()
            },
        },
    };
    let selection = select_default_routes(&entries);
    let ifindex = match action {
        RouteAction::Add => selection.ifindex,
        // Deletion matches by prefix so routes on an interface that is already
        // gone can still be removed.
        RouteAction::Delete => None,
    };
    Ok(RouteContext {
        engine: std::sync::Mutex::new(Some(engine)),
        _marker: std::marker::PhantomData,
        ifindex,
        gateways: (selection.v4, selection.v6),
    })
}

/// Shared context for route table operations: the OS handle, the default
/// interface index (when available), and the default gateways.
pub struct RouteContext<'a> {
    #[cfg(not(target_os = "linux"))]
    handle: &'a Handle,
    #[cfg(target_os = "linux")]
    engine: std::sync::Mutex<Option<LinuxEngine>>,
    #[cfg(target_os = "linux")]
    _marker: std::marker::PhantomData<&'a Handle>,
    ifindex: Option<u32>,
    gateways: (Option<Ipv4Addr>, Option<Ipv6Addr>),
}

impl RouteContext<'_> {
    /// Create a context for adding routes, resolving the default gateways.
    pub async fn for_add(handle: &Handle) -> RouteResult<RouteContext<'_>> {
        #[cfg(target_os = "linux")]
        {
            let _ = handle;
            linux_context(RouteAction::Add).await
        }
        #[cfg(not(target_os = "linux"))]
        {
            let entries: Vec<RouteEntry> =
                handle.list().await?.iter().map(RouteEntry::from).collect();
            let selection = select_default_routes(&entries);
            Ok(RouteContext {
                handle,
                ifindex: selection.ifindex,
                gateways: (selection.v4, selection.v6),
            })
        }
    }

    /// Create a context for deleting routes; gateways are not needed here.
    pub fn for_delete(handle: &Handle) -> RouteResult<RouteContext<'_>> {
        #[cfg(target_os = "linux")]
        {
            let _ = handle;
            Ok(RouteContext {
                engine: std::sync::Mutex::new(None),
                _marker: std::marker::PhantomData,
                ifindex: None,
                gateways: (None, None),
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            Ok(RouteContext {
                handle,
                ifindex: None,
                gateways: (None, None),
            })
        }
    }

    fn gateway_for(&self, route: &IpNet) -> Option<IpAddr> {
        gateway_for(self.gateways, route.addr().is_ipv4())
    }

    #[cfg(target_os = "linux")]
    fn engine_handle(&self) -> RouteResult<rtnetlink::Handle> {
        let mut guard = self
            .engine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_none() {
            *guard = Some(LinuxEngine::new()?);
        }
        let engine = guard.as_ref().ok_or(RouteOpError::HandleInitError)?;
        Ok(engine.handle.clone())
    }

    /// Add one route entry to routing table.
    pub async fn add(&self, route: &IpNet) -> RouteResult<()> {
        let gateway = self
            .gateway_for(route)
            .ok_or(RouteOpError::NoGatewayError)?;
        #[cfg(target_os = "linux")]
        {
            let handle = self.engine_handle()?;
            linux_add_route(&handle, route, gateway, self.ifindex).await
        }
        #[cfg(not(target_os = "linux"))]
        {
            let ifindex = self.ifindex.ok_or_else(|| {
                RouteOpError::GetInterfaceError("default interface index is unavailable".to_owned())
            })?;
            let route_item = Route::new(route.addr(), route.prefix_len())
                .with_gateway(gateway)
                .with_ifindex(ifindex);
            self.handle
                .add(&route_item)
                .await
                .map_err(classify_add_error)
        }
    }

    /// Delete route entry from routing table.
    pub async fn delete(&self, route: &IpNet) -> RouteResult<()> {
        #[cfg(target_os = "linux")]
        {
            let handle = self.engine_handle()?;
            let gateway = self.gateway_for(route);
            match linux_delete_route(&handle, route, gateway, self.ifindex).await {
                Err(RouteOpError::RouteNotFoundError) if gateway.is_some() => {
                    linux_delete_route(&handle, route, None, self.ifindex).await
                },
                result => result,
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let entries = self.handle.list().await?;
            self.delete_from_table(route, &entries).await
        }
    }

    #[cfg(not(target_os = "linux"))]
    async fn delete_from_table(&self, route: &IpNet, entries: &[Route]) -> RouteResult<()> {
        let index = find_route_index(entries, route, self.ifindex)
            .ok_or(RouteOpError::RouteNotFoundError)?;
        self.handle
            .delete(&entries[index])
            .await
            .map_err(classify_delete_error)
    }
}

/// net-route surfaces OS failures as plain `std::io::Error`s, so map the
/// well-known cases onto dedicated error variants.
fn classify_add_error(err: std::io::Error) -> RouteOpError {
    if is_already_exists(&err) {
        return RouteOpError::RouteAlreadyExistsError;
    }
    err.into()
}

fn is_already_exists(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::AlreadyExists {
        return true;
    }
    // Linux netlink EEXIST (17), Windows ERROR_OBJECT_ALREADY_EXISTS (5010).
    if matches!(err.raw_os_error(), Some(17 | 5010)) {
        return true;
    }
    // net-route reports Linux netlink errors as a plain message with `Other`.
    err.kind() == std::io::ErrorKind::Other && err.to_string().contains("exists")
}

fn classify_delete_error(err: std::io::Error) -> RouteOpError {
    // Linux netlink ESRCH (3), Windows ERROR_NOT_FOUND (1168).
    if err.kind() == std::io::ErrorKind::NotFound || matches!(err.raw_os_error(), Some(3 | 1168)) {
        return RouteOpError::RouteNotFoundError;
    }
    err.into()
}

/// Add one route entry to routing table.
///
/// Creates a new [`RouteContext`] per call; use [`add_routes`] for multiple routes.
pub async fn add_route(handle: &Handle, route: &IpNet) -> RouteResult<()> {
    RouteContext::for_add(handle).await?.add(route).await
}

/// Delete route entry from routing table.
///
/// Creates a new [`RouteContext`] per call; use [`del_routes`] for multiple routes.
pub async fn del_route(handle: &Handle, route: &IpNet) -> RouteResult<()> {
    RouteContext::for_delete(handle)?.delete(route).await
}

/// Apply multiple routes to the routing table.
///
/// Individual failures do not abort the batch: already-satisfied entries are
/// counted as ignored, other errors are logged, and the batch returns
/// [`RouteOpError::ApplyError`] if any route failed.
async fn apply_routes(routes: &[IpNet], action: RouteAction) -> RouteResult<()> {
    info!("{} {} routes...", action.verb(), routes.len());
    #[cfg(target_os = "linux")]
    let ctx = linux_context(action).await?;
    #[cfg(not(target_os = "linux"))]
    let handle = Handle::new().map_err(handle_init_error)?;
    #[cfg(not(target_os = "linux"))]
    let ctx = match action {
        RouteAction::Add => RouteContext::for_add(&handle).await?,
        RouteAction::Delete => RouteContext::for_delete(&handle)?,
    };
    #[cfg(not(target_os = "linux"))]
    let delete_table = match action {
        RouteAction::Delete => Some(handle.list().await?),
        RouteAction::Add => None,
    };

    let mut selected = Vec::with_capacity(routes.len());
    if matches!(action, RouteAction::Add) {
        let mut skipped_v4 = 0_usize;
        let mut skipped_v6 = 0_usize;
        for route in routes {
            if ctx.gateway_for(route).is_some() {
                selected.push(route);
            } else if route.addr().is_ipv4() {
                skipped_v4 += 1;
            } else {
                skipped_v6 += 1;
            }
        }
        if skipped_v4 > 0 {
            warn!("No IPv4 default gateway, skipping {skipped_v4} IPv4 route(s).");
        }
        if skipped_v6 > 0 {
            warn!("No IPv6 default gateway, skipping {skipped_v6} IPv6 route(s).");
        }
        if !routes.is_empty() && selected.is_empty() {
            return Err(RouteOpError::NoGatewayError);
        }
    } else {
        selected.extend(routes.iter());
    }

    let mut applied = 0_usize;
    let mut ignored = 0_usize;
    let mut failed = 0_usize;
    let mut stream = stream::iter(selected.into_iter().map(|route| {
        let ctx = &ctx;
        #[cfg(not(target_os = "linux"))]
        let delete_table = delete_table.as_deref();
        async move {
            let result = match action {
                RouteAction::Add => ctx.add(route).await,
                #[cfg(target_os = "linux")]
                RouteAction::Delete => ctx.delete(route).await,
                #[cfg(not(target_os = "linux"))]
                RouteAction::Delete => match delete_table {
                    Some(entries) => ctx.delete_from_table(route, entries).await,
                    None => ctx.delete(route).await,
                },
            };
            (route, result)
        }
    }))
    .buffer_unordered(MAX_CONCURRENT_ROUTE_OPS);

    while let Some((route, result)) = stream.next().await {
        match result {
            Ok(()) => applied += 1,
            Err(err) if action.is_ignorable(&err) => ignored += 1,
            Err(err) => {
                failed += 1;
                error!("Error while applying route {route}: {err}");
            },
        }
    }
    info!("Routes applied: {applied}, ignored: {ignored}, failed: {failed}.");
    if matches!(action, RouteAction::Delete) && applied == 0 && ignored > 0 {
        warn!("No routes were removed; {ignored} route(s) did not match or were already absent.");
    }
    if failed > 0 {
        return Err(RouteOpError::ApplyError { failed });
    }
    Ok(())
}

/// Add multiple routes to routing table.
pub async fn add_routes(routes: &[IpNet]) -> RouteResult<()> {
    apply_routes(routes, RouteAction::Add).await
}

/// Delete multiple routes from routing table.
pub async fn del_routes(routes: &[IpNet]) -> RouteResult<()> {
    apply_routes(routes, RouteAction::Delete).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        destination: &str,
        prefix: u8,
        gateway: Option<&str>,
        ifindex: Option<u32>,
        metric: Option<u32>,
        table: Option<u8>,
    ) -> RouteEntry {
        RouteEntry {
            destination: destination.parse().unwrap(),
            prefix,
            gateway: gateway.map(|gateway| gateway.parse().unwrap()),
            ifindex,
            metric,
            table,
        }
    }

    #[test]
    fn test_is_already_exists() {
        assert!(is_already_exists(&std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "5010: error creating entry",
        )));
        assert!(is_already_exists(&std::io::Error::from_raw_os_error(17)));
        assert!(is_already_exists(&std::io::Error::from_raw_os_error(5010)));
        assert!(is_already_exists(&std::io::Error::other(
            "Received a netlink error message File exists (os error 17)",
        )));
        assert!(!is_already_exists(&std::io::Error::other(
            "Received a netlink error message Network is unreachable (os error 101)",
        )));
    }

    #[test]
    fn test_classify_delete_error() {
        assert!(matches!(
            classify_delete_error(std::io::Error::from_raw_os_error(3)),
            RouteOpError::RouteNotFoundError
        ));
        assert!(matches!(
            classify_delete_error(std::io::Error::from_raw_os_error(1168)),
            RouteOpError::RouteNotFoundError
        ));
        assert!(matches!(
            classify_delete_error(std::io::Error::from(std::io::ErrorKind::NotFound)),
            RouteOpError::RouteNotFoundError
        ));
        assert!(matches!(
            classify_delete_error(std::io::Error::from_raw_os_error(13)),
            RouteOpError::OpError(_)
        ));
    }

    #[test]
    fn test_select_default_routes_prefers_lowest_metric() {
        let entries = vec![
            entry(
                "0.0.0.0",
                0,
                Some("192.168.1.1"),
                Some(2),
                Some(200),
                Some(254),
            ),
            entry(
                "0.0.0.0",
                0,
                Some("192.168.1.254"),
                Some(3),
                Some(100),
                Some(254),
            ),
            entry("::", 0, Some("fe80::1"), Some(3), Some(300), Some(254)),
        ];
        let selection = select_default_routes(&entries);
        assert_eq!(selection.ifindex, Some(3));
        assert_eq!(
            selection.v4,
            Some("192.168.1.254".parse::<Ipv4Addr>().unwrap())
        );
        assert_eq!(selection.v6, Some("fe80::1".parse::<Ipv6Addr>().unwrap()));
    }

    #[test]
    fn test_select_default_routes_ignores_invalid_candidates() {
        let entries = vec![
            entry("0.0.0.0", 0, Some("0.0.0.0"), Some(2), Some(0), Some(254)),
            entry(
                "10.0.0.0",
                8,
                Some("192.168.2.1"),
                Some(2),
                Some(0),
                Some(254),
            ),
            entry(
                "0.0.0.0",
                0,
                Some("192.168.3.1"),
                Some(4),
                Some(0),
                Some(100),
            ),
        ];
        assert_eq!(
            select_default_routes(&entries),
            DefaultRouteSelection::default()
        );
    }

    #[test]
    fn test_select_default_routes_uses_first_on_metric_tie() {
        let entries = vec![
            entry(
                "0.0.0.0",
                0,
                Some("192.168.1.1"),
                Some(2),
                Some(100),
                Some(254),
            ),
            entry(
                "0.0.0.0",
                0,
                Some("192.168.1.2"),
                Some(3),
                Some(100),
                Some(254),
            ),
        ];
        let selection = select_default_routes(&entries);
        assert_eq!(selection.ifindex, Some(2));
        assert_eq!(
            selection.v4,
            Some("192.168.1.1".parse::<Ipv4Addr>().unwrap())
        );
        assert_eq!(selection.v6, None);
    }

    #[test]
    fn test_gateway_for() {
        let both = (
            Some("192.168.1.1".parse::<Ipv4Addr>().unwrap()),
            Some("fe80::1".parse::<Ipv6Addr>().unwrap()),
        );
        assert_eq!(
            gateway_for(both, true),
            Some("192.168.1.1".parse::<IpAddr>().unwrap())
        );
        assert_eq!(
            gateway_for(both, false),
            Some("fe80::1".parse::<IpAddr>().unwrap())
        );
        let v4_only = (Some("192.168.1.1".parse::<Ipv4Addr>().unwrap()), None);
        #[cfg(not(windows))]
        assert_eq!(gateway_for(v4_only, false), None);
        #[cfg(windows)]
        assert_eq!(
            gateway_for(v4_only, false),
            Some("192.168.1.1".parse::<IpAddr>().unwrap())
        );
        assert_eq!(gateway_for((None, None), true), None);
    }

    #[test]
    fn test_find_route_index_prefers_default_interface() {
        let prefix: IpNet = "10.0.0.0/8".parse().unwrap();
        let routes = vec![
            Route::new("10.0.0.0".parse().unwrap(), 8).with_ifindex(2),
            Route::new("10.0.0.0".parse().unwrap(), 8).with_ifindex(3),
            Route::new("10.0.0.0".parse().unwrap(), 16).with_ifindex(3),
        ];
        assert_eq!(find_route_index(&routes, &prefix, Some(3)), Some(1));
        assert_eq!(find_route_index(&routes, &prefix, Some(4)), Some(0));
        assert_eq!(find_route_index(&routes, &prefix, None), Some(0));
        let missing: IpNet = "192.168.0.0/16".parse().unwrap();
        assert_eq!(find_route_index(&routes, &missing, None), None);
    }

    #[test]
    fn test_route_entry_from_net_route() {
        let route = Route::new("10.0.0.0".parse().unwrap(), 8)
            .with_gateway("192.168.1.1".parse().unwrap())
            .with_ifindex(2);
        let entry = RouteEntry::from(&route);
        assert_eq!(entry.destination, "10.0.0.0".parse::<IpAddr>().unwrap());
        assert_eq!(entry.prefix, 8);
        assert_eq!(
            entry.gateway,
            Some("192.168.1.1".parse::<IpAddr>().unwrap())
        );
        assert_eq!(entry.ifindex, Some(2));
        #[cfg(target_os = "linux")]
        assert_eq!(entry.table, Some(MAIN_ROUTE_TABLE));
        #[cfg(not(target_os = "linux"))]
        assert_eq!(entry.table, None);
    }

    #[tokio::test]
    async fn test_get_gateway() {
        let handle = Handle::new().unwrap();
        let result = get_gateway(&handle).await;
        assert!(result.is_ok());
        let result = result.unwrap();
        assert!(result.0.is_some() || result.1.is_some());
        dbg!(result);
    }

    async fn test_add_remove_route(dest: IpAddr, prefix: u8) {
        let handle = Handle::new().unwrap();
        let net = IpNet::new(dest, prefix).unwrap();
        if let Err(err) = del_route(&handle, &net).await {
            assert!(
                matches!(&err, RouteOpError::RouteNotFoundError),
                "unexpected pre-clean error: {err}"
            );
        }

        add_route(&handle, &net).await.unwrap();

        assert!(
            handle
                .list()
                .await
                .unwrap()
                .into_iter()
                .any(|r| r.destination == net.addr() && r.prefix == net.prefix_len())
        );

        del_route(&handle, &net).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "Test this as Administrator."]
    async fn test_add_remove_route_v6() {
        test_add_remove_route("2001:253::".parse::<IpAddr>().unwrap(), 128).await;
    }

    #[tokio::test]
    #[ignore = "Test this as Administrator."]
    async fn test_add_remove_route_v4() {
        test_add_remove_route(IpAddr::from([123, 123, 123, 123]), 32).await;
    }
}
