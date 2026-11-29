use alloc::format;
use alloc::string::String;

use embedded_io_async::{Read, Write};
use serde::{Deserialize, Serialize};

use esp32rig_core::model::{ChatRequest as ModelRequest, Message, Model, Role, ToolCall};

const REQUEST_BUFFER_SIZE: usize = 1024;
const RESPONSE_BUFFER_SIZE: usize = 2048;

#[derive(Debug)]
pub enum HttpApiError {
    ReadError,
    WriteError,
    InvalidRequest,
    RequestTooLarge,
    InvalidJson,
    ModelError,
    SerializationError,
}

#[derive(Debug, Deserialize)]
pub struct ChatApiRequest {
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct ChatApiResponse<'a> {
    pub response: &'a str,
}

pub async fn handle_connection<S, M>(stream: &mut S, model: &mut M) -> Result<(), HttpApiError>
where
    S: Read + Write,
    M: Model,
{
    let mut request_buffer = [0u8; REQUEST_BUFFER_SIZE];
    let mut received = 0usize;

    // Read HTTP headers.
    let header_end = loop {
        let size = stream
            .read(&mut request_buffer[received..])
            .await
            .map_err(|_| HttpApiError::ReadError)?;

        if size == 0 {
            return Err(HttpApiError::InvalidRequest);
        }

        received += size;

        if let Some(position) = request_buffer[..received]
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
        {
            break position + 4;
        }

        if received == REQUEST_BUFFER_SIZE {
            return Err(HttpApiError::RequestTooLarge);
        }
    };

    let headers = core::str::from_utf8(&request_buffer[..header_end])
        .map_err(|_| HttpApiError::InvalidRequest)?;

    let first_line = headers.lines().next().ok_or(HttpApiError::InvalidRequest)?;

    if first_line != "POST /api/chat HTTP/1.1" && first_line != "POST /api/chat HTTP/1.0" {
        return Err(HttpApiError::InvalidRequest);
    }

    let content_length = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;

            if name.eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .ok_or(HttpApiError::InvalidRequest)?;

    let body_end = header_end
        .checked_add(content_length)
        .filter(|end| *end <= REQUEST_BUFFER_SIZE)
        .ok_or(HttpApiError::RequestTooLarge)?;

    // Read HTTP body.
    while received < body_end {
        let size = stream
            .read(&mut request_buffer[received..body_end])
            .await
            .map_err(|_| HttpApiError::ReadError)?;

        if size == 0 {
            return Err(HttpApiError::InvalidRequest);
        }

        received += size;
    }

    // Deserialize JSON.
    let incoming: ChatApiRequest = serde_json::from_slice(&request_buffer[header_end..body_end])
        .map_err(|_| HttpApiError::InvalidJson)?;

    // Create model request.
    let messages = [Message::new(Role::User, &incoming.message)];

    let request = ModelRequest {
        messages: &messages,
        tools: &[],
    };

    let mut response_buffer = [0u8; RESPONSE_BUFFER_SIZE];
    let mut tool_call_buffer: [ToolCall<'_>; 0] = [];

    // Execute AI model.
    let response = model
        .chat(&request, &mut response_buffer, &mut tool_call_buffer)
        .await
        .map_err(|_| HttpApiError::ModelError)?;

    let content = response.content.unwrap_or("");

    // Serialize JSON response.
    let body = serde_json::to_vec(&ChatApiResponse { response: content })
        .map_err(|_| HttpApiError::SerializationError)?;

    let response_headers = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\
         \r\n",
        body.len()
    );

    stream
        .write_all(response_headers.as_bytes())
        .await
        .map_err(|_| HttpApiError::WriteError)?;

    stream
        .write_all(&body)
        .await
        .map_err(|_| HttpApiError::WriteError)?;

    stream.flush().await.map_err(|_| HttpApiError::WriteError)?;

    Ok(())
}