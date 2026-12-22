mod socket;
pub mod tls;

// HiChat: for rt/mod.rs.
#[cfg(feature = "_rt-tokio")]
pub use socket::DIAL;
pub use socket::{
    connect_tcp, connect_uds, BufferedSocket, Socket, SocketIntoBox, WithSocket, WriteBuffer,
};
