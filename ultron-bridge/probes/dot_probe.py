"""A server with one tool that always returns the same dummy text, to learn what Dot sends.

Run it from ultron-bridge/ with: python -m probes.dot_probe --client <client file>
"""

import argparse
import logging
from pathlib import Path

import uvicorn
from mcp.server.mcpserver import Context
from mcp_types import ToolAnnotations
from starlette.applications import Starlette

from core.access import conversation_code
from core.auth import (
    ClientConfig,
    ConfigError,
    call_metadata,
    http_app,
    load_clients,
    protected_server,
)

DUMMY_REPLY = "ultron-bridge probe: fixed dummy text, no project data"

logger = logging.getLogger("ultron_bridge.probe")


def create_probe(client: ClientConfig) -> Starlette:
    server, tokens = protected_server("ultron-bridge-probe", [client])

    @server.tool(annotations=ToolAnnotations(read_only_hint=True), structured_output=False)
    def bridge_probe(context: Context) -> str:
        """Return a fixed dummy text. It takes no input and reads no data."""
        principal = tokens.principal(context)
        metadata = call_metadata(context)
        codes = {name: conversation_code(str(value))[:8] for name, value in metadata.items()}
        logger.info("client=%s metadata_codes=%s", principal.client, codes)
        return DUMMY_REPLY

    return http_app(server, client.audience)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--client", type=Path, required=True)
    parser.add_argument("--port", type=int, default=8792)
    options = parser.parse_args()

    logging.basicConfig(level=logging.INFO)
    [client] = load_clients([options.client])
    if client.name != "dot":
        raise ConfigError("the probe is for the dot client only")
    uvicorn.run(create_probe(client), host="127.0.0.1", port=options.port, access_log=False)


if __name__ == "__main__":
    main()
