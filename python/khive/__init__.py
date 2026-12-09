"""khive: Python client for the khive knowledge-graph database.

Talks to the khived daemon over its native Unix-socket wire; never opens
the database file. See `client.Khive` for the API and `transport` for the
wire contract.
"""

from .binary import BinaryNotFoundError, find_kkernel
from .client import Khive
from .cloud import cloud
from .errors import (
    AuthError,
    BadRequest,
    BatchError,
    ConfigMismatch,
    FrameTooLarge,
    HttpError,
    KhiveError,
    OperationError,
    ProtocolMismatch,
    RateLimited,
    RequestRejected,
    ServerError,
    TransportError,
    http_op_error_code,
)
from .models import (
    Attachment,
    Edge,
    EdgeRelation,
    Embedding,
    Entity,
    Incidence,
    Note,
    OpError,
    OpResult,
    Page,
    RecallHit,
    RecallOutcome,
)
from .ops import encode, op
from .transport import (
    AsyncHttpTransport,
    AsyncSession,
    AsyncSocketTransport,
    HttpTransport,
    Session,
    SocketTransport,
    Transport,
)

__all__ = [
    "AsyncHttpTransport",
    "AsyncSession",
    "AsyncSocketTransport",
    "Attachment",
    "AuthError",
    "BadRequest",
    "BatchError",
    "BinaryNotFoundError",
    "ConfigMismatch",
    "Edge",
    "EdgeRelation",
    "Embedding",
    "Entity",
    "FrameTooLarge",
    "HttpError",
    "HttpTransport",
    "Incidence",
    "Khive",
    "KhiveError",
    "Note",
    "OpError",
    "OpResult",
    "OperationError",
    "Page",
    "ProtocolMismatch",
    "RateLimited",
    "RecallHit",
    "RecallOutcome",
    "RequestRejected",
    "ServerError",
    "Session",
    "SocketTransport",
    "Transport",
    "TransportError",
    "cloud",
    "encode",
    "find_kkernel",
    "http_op_error_code",
    "op",
]

__version__ = "0.28.0"
