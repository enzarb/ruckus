pub mod adapter;
pub mod protocol;
pub mod stdio;
pub mod uplink;

pub use adapter::{AcpAgentAdapter, AcpPermissionBridge};
pub use protocol::{
    AcpError, AcpMessage, AcpNotification, AcpRequest, AcpResponse, UplinkFrame,
};
pub use stdio::serve_stdio;
pub use uplink::{UplinkConfig, connect_uplink};
