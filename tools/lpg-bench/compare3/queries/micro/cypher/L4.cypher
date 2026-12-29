MATCH (a:N {id: $s})-[]->()-[]->()-[]->(c) RETURN count(DISTINCT c) AS c
