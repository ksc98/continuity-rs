//! Short-lived receiver advertisements. A missed goodbye must not leave
//! an hour-long listing for a receiver that exits after one transfer.
use anyhow::Result;
use owly_airdrop::proto::mdns::{MAX_MESSAGE, MDNS_GROUP, MDNS_PORT, Message, Service};
use socket2::{Domain, Socket, Type};
use std::{
    net::{Ipv6Addr, SocketAddr, SocketAddrV6},
    time::Duration,
};
use tokio::{
    net::UdpSocket,
    sync::oneshot,
    time::{MissedTickBehavior, interval},
};

const TTL: u32 = 15;

fn short_lived(packet: &[u8]) -> Result<Vec<u8>> {
    let mut msg = Message::decode(packet)?;
    for record in msg
        .answers
        .iter_mut()
        .chain(&mut msg.additional)
        .chain(&mut msg.authority)
    {
        record.ttl = record.ttl.min(TTL);
    }
    Ok(msg.encode())
}

pub fn advertise(index: u32, service: Service) -> Result<oneshot::Sender<()>> {
    let socket = Socket::new(Domain::IPV6, Type::DGRAM, None)?;
    socket.set_only_v6(true)?;
    socket.set_reuse_address(true)?;
    socket.set_reuse_port(true)?;
    socket.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, MDNS_PORT)).into())?;
    socket.join_multicast_v6(&MDNS_GROUP, index)?;
    socket.set_multicast_if_v6(index)?;
    socket.set_multicast_hops_v6(255)?;
    socket.set_multicast_loop_v6(false)?;
    socket.set_nonblocking(true)?;
    let socket = UdpSocket::from_std(socket.into())?;
    let dest = SocketAddrV6::new(MDNS_GROUP, MDNS_PORT, 0, index);
    let announcement = short_lived(&service.announcement())?;
    let (stop, mut stopped) = oneshot::channel();
    tokio::spawn(async move {
        let mut buf = vec![0; MAX_MESSAGE];
        // Cover a full channel sequence, then pause before refreshing.
        let mut tick = interval(Duration::from_micros(16400));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut slot = 0;
        loop {
            tokio::select! {
                _=&mut stopped=>break,
                _=tick.tick()=>{
                    let _=socket.send_to(&announcement,dest).await;
                    slot+=1;
                    if slot==64{tick.reset_after(Duration::from_secs(3));slot=0;}
                }
                packet=socket.recv_from(&mut buf)=>{
                    let Ok((n,SocketAddr::V6(peer)))=packet else {break};
                    if peer.scope_id()!=index || !peer.ip().is_unicast_link_local(){continue;}
                    let Ok(query)=Message::decode(&buf[..n]) else {continue};
                    let Some(reply)=service.answer(&query,peer.port()!=MDNS_PORT) else {continue};
                    if let Ok(bytes)=short_lived(&reply.message){
                        let _=socket.send_to(&bytes,if reply.unicast{peer}else{dest}).await;
                    }
                }
            }
        }
        let goodbye = service.goodbye();
        tick.reset_immediately();
        for _ in 0..30 {
            tick.tick().await;
            let _ = socket.send_to(&goodbye, dest).await;
        }
    });
    Ok(stop)
}

#[test]
fn expires_every_record_without_extending_goodbyes() -> Result<()> {
    use owly_airdrop::proto::mdns::{Question, rtype};
    let service = Service {
        instance: "abc123abc123".into(),
        host: "abc123abc123".into(),
        port: 1234,
        addr: Ipv6Addr::LOCALHOST,
        flags: 0x89,
    };
    let query = Message {
        questions: vec![Question {
            name: service.records()[0].name.clone(),
            qtype: rtype::PTR,
            unicast: false,
        }],
        ..Default::default()
    };
    for (packet, ttl) in [
        (service.announcement(), TTL),
        (service.answer(&query, false).unwrap().message, TTL),
        (service.answer(&query, true).unwrap().message, 10),
        (service.goodbye(), 0),
    ] {
        let decoded = Message::decode(&short_lived(&packet)?)?;
        assert_eq!(decoded.answers.len() + decoded.additional.len(), 4);
        assert!(
            decoded
                .answers
                .iter()
                .chain(&decoded.additional)
                .all(|r| r.ttl == ttl)
        );
    }
    Ok(())
}
