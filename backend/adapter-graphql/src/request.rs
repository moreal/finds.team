use necrassrs::{ExecutionOptions, OperationType, Request};
use reed_compiler::ast::{Definition, Document};
use serde_json::{Map, Value};

use crate::stack::with_large_stack;

#[derive(Clone, Debug, Default)]
pub struct GraphqlRequest {
    pub query: String,
    pub operation_name: Option<String>,
    pub variables: Map<String, Value>,
}

/// Whether the request unambiguously selects an operation other than a query. [`crate::GraphqlApi`]
/// refuses to execute a mutation for which this returns false.
pub fn requires_csrf(request: &GraphqlRequest) -> bool {
    with_large_stack(|| selected_operation(request)).is_some_and(|operation| operation != OperationType::Query)
}

fn selected_operation(request: &GraphqlRequest) -> Option<OperationType> {
    let mut parser = Document::parser().token_limit(ExecutionOptions::default().token_limit);
    let document = parser.parse_ast(request.query.as_str(), "request.graphql").ok()?;
    let name = request.operation_name.as_deref();
    let mut selected = document.definitions.iter().filter_map(|definition| match definition {
        Definition::OperationDefinition(operation) if name.is_none() || operation.name.as_deref() == name => {
            Some(operation.operation_type)
        }
        _ => None,
    });
    let operation = selected.next()?;
    selected.next().is_none().then_some(operation)
}

impl From<GraphqlRequest> for Request {
    fn from(request: GraphqlRequest) -> Self {
        let mutations_allowed = requires_csrf(&request);
        let variables = request.variables.into_iter().map(|(name, value)| (name.into(), value.into())).collect();
        let selected = Self::new(request.query).with_variables(variables).with_mutations_allowed(mutations_allowed);
        match request.operation_name {
            Some(name) => selected.with_operation_name(name),
            None => selected,
        }
    }
}
